#!/usr/bin/env python3
"""蜂巢 Hive 本地设备执行器（MVP）

由 Tauri 桌面壳启动，使用设备 Token 主动连接云端：
- 心跳上报平台 / 版本 / 能力
- 长轮询拉取设备任务
- 执行白名单动作并回传结果

当前 MVP 动作：
  ping / system_info / echo / list_dir / read_file / write_file / screenshot(可选，依赖 Pillow)
  browser_open / browser_title / browser_screenshot / browser_click / browser_type / browser_close
  browser_wait / browser_text / browser_value / browser_select / browser_press（CDP，使用本机 Edge/Chrome）
"""
import argparse
import atexit
import base64
import io
import json
import os
import platform
import shutil
import socket
import subprocess
import sys
import tempfile
import threading
import time
import urllib.error
import urllib.parse
import urllib.request
from pathlib import Path

from policy import check_confirmation, enabled_actions, get_action, resolve_path

import websocket

VERSION = os.environ.get("HIVE_APP_VERSION") or "0.0.0"
CAPABILITIES = enabled_actions()

APP_ALIASES = {
    "网易云": ["网易云音乐", "网易云", "cloudmusic", "netease cloud music"],
    "网易云音乐": ["网易云音乐", "网易云", "cloudmusic", "netease cloud music"],
    "wps": ["wps office", "wps"],
    "微信": ["wechat", "微信"],
    "qq": ["qq"],
    "浏览器": ["microsoft edge", "edge", "chrome", "浏览器"],
    "记事本": ["notepad", "记事本"],
    "计算器": ["calculator", "calc", "计算器"],
    "资源管理器": ["文件资源管理器", "explorer"],
}


def open_app(name):
    """只按白名单别名打开已安装应用，不接受任意命令或路径。"""
    raw = str(name or "").strip()
    key = raw.lower()
    aliases = APP_ALIASES.get(raw) or APP_ALIASES.get(key)
    if not aliases:
        raise ValueError("未登记的应用: " + raw)

    if platform.system() == "Windows":
        roots = []
        appdata = os.environ.get("APPDATA")
        programdata = os.environ.get("ProgramData")
        if appdata:
            roots.append(Path(appdata) / "Microsoft" / "Windows" / "Start Menu" / "Programs")
        if programdata:
            roots.append(Path(programdata) / "Microsoft" / "Windows" / "Start Menu" / "Programs")
        for root in roots:
            if not root.exists():
                continue
            for shortcut in root.rglob("*.lnk"):
                label = shortcut.stem.lower()
                if any(alias in label for alias in aliases):
                    os.startfile(str(shortcut))
                    return {"name": raw, "launched": str(shortcut), "kind": "shortcut"}

        candidates = [
            Path(os.environ.get("LOCALAPPDATA", "")) / "NetEase" / "CloudMusic" / "cloudmusic.exe",
            Path(r"C:\Program Files\NetEase\CloudMusic\cloudmusic.exe"),
            Path(r"C:\Program Files (x86)\NetEase\CloudMusic\cloudmusic.exe"),
            Path(r"C:\Program Files\WPS Office\ksolaunch.exe"),
            Path(r"C:\Program Files (x86)\WPS Office\ksolaunch.exe"),
        ]
        for candidate in candidates:
            if candidate.exists():
                os.startfile(str(candidate))
                return {"name": raw, "launched": str(candidate), "kind": "path"}

    for alias in aliases:
        exe = shutil.which(alias)
        if exe:
            subprocess.Popen([exe])
            return {"name": raw, "launched": exe, "kind": "which"}
    raise FileNotFoundError("未找到已安装应用: " + raw)


class BrowserSession:
    """基于 Edge/Chrome DevTools Protocol 的最小浏览器会话。"""

    def __init__(self):
        self.proc = None
        self.port = None
        self.ws = None
        self._id = 0
        self.headless = False

    def _find_browser(self):
        env = os.environ.get("HIVE_BROWSER_PATH", "").strip()
        if env and Path(env).exists():
            return env
        candidates = [
            r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe",
            r"C:\Program Files\Microsoft\Edge\Application\msedge.exe",
            r"C:\Program Files\Google\Chrome\Application\chrome.exe",
            r"C:\Program Files (x86)\Google\Chrome\Application\chrome.exe",
        ]
        for item in candidates:
            if Path(item).exists():
                return item
        for name in ("msedge", "chrome", "chromium", "google-chrome", "chromium-browser"):
            found = shutil.which(name)
            if found:
                return found
        raise RuntimeError("未找到 Edge/Chrome，可设置 HIVE_BROWSER_PATH")

    @staticmethod
    def _free_port():
        sock = socket.socket()
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]
        sock.close()
        return port

    @staticmethod
    def _wait_http(url, timeout=15):
        end = time.time() + timeout
        last = None
        while time.time() < end:
            try:
                with urllib.request.urlopen(url, timeout=1) as resp:
                    return json.loads(resp.read().decode("utf-8"))
            except Exception as exc:
                last = exc
                time.sleep(0.2)
        raise RuntimeError("浏览器启动超时: " + str(last))

    def _targets(self):
        with urllib.request.urlopen(f"http://127.0.0.1:{self.port}/json/list", timeout=5) as resp:
            return json.loads(resp.read().decode("utf-8"))

    @staticmethod
    def _port_alive(port):
        if not port:
            return False
        try:
            with urllib.request.urlopen(f"http://127.0.0.1:{port}/json/version", timeout=1) as resp:
                return resp.status == 200
        except Exception:
            return False

    @staticmethod
    def _profile_dir():
        return Path(tempfile.gettempdir()) / "hive-browser-profile"

    def _kill_profile_processes(self):
        """只清理使用 hive-browser-profile 的浏览器进程，避免误杀用户日常浏览器。"""
        profile = str(self._profile_dir())
        try:
            if platform.system() == "Windows":
                script = (
                    "Get-CimInstance Win32_Process | "
                    "Where-Object { $_.CommandLine -like '*hive-browser-profile*' } | "
                    "ForEach-Object { Stop-Process -Id $_.ProcessId -Force }"
                )
                subprocess.run(["powershell", "-NoProfile", "-Command", script],
                               stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=8)
            else:
                subprocess.run(["pkill", "-f", "hive-browser-profile"],
                               stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=8)
        except Exception:
            pass

    def _connect_page(self):
        page = next((t for t in self._targets() if t.get("type") == "page"), None)
        if not page:
            req = urllib.request.Request(f"http://127.0.0.1:{self.port}/json/new?about:blank", method="PUT")
            with urllib.request.urlopen(req, timeout=5) as resp:
                page = json.loads(resp.read().decode("utf-8"))
        ws_url = page.get("webSocketDebuggerUrl")
        if not ws_url:
            raise RuntimeError("未找到浏览器页面 WebSocket")
        self.ws = websocket.create_connection(ws_url, timeout=20, suppress_origin=True)
        self._id = 0
        self._send("Page.enable")
        self._send("Runtime.enable")

    def _send(self, method, params=None):
        if not self.ws:
            raise RuntimeError("浏览器未连接")
        self._id += 1
        mid = self._id
        self.ws.send(json.dumps({"id": mid, "method": method, "params": params or {}}))
        end = time.time() + 30
        while time.time() < end:
            msg = json.loads(self.ws.recv())
            if msg.get("id") == mid:
                if "error" in msg:
                    raise RuntimeError("CDP " + method + ": " + str(msg["error"]))
                return msg.get("result") or {}
        raise RuntimeError("CDP 超时: " + method)

    def _eval(self, expr):
        out = self._send("Runtime.evaluate", {
            "expression": expr,
            "returnByValue": True,
            "awaitPromise": True,
        })
        if out.get("exceptionDetails"):
            raise RuntimeError("JS 错误: " + str(out["exceptionDetails"].get("text") or ""))
        return (out.get("result") or {}).get("value")

    def start(self, headless=False):
        headless = bool(headless)
        if self.port and self._port_alive(self.port):
            if headless == self.headless and self.ws:
                return
            if headless != self.headless:
                self.close()
            else:
                self._connect_page()
                return
        self.close()
        self.headless = headless
        self.port = self._free_port()
        profile_dir = self._profile_dir()
        profile_dir.mkdir(parents=True, exist_ok=True)
        args = [
            self._find_browser(),
            f"--remote-debugging-port={self.port}",
            f"--user-data-dir={profile_dir}",
            "--no-first-run",
            "--no-default-browser-check",
            "--disable-popup-blocking",
            "--window-size=1280,900",
            "--disable-features=HttpsUpgrades,HttpsFirstBalancedMode,HttpsFirstModeV2",
        ]
        if headless:
            args.append("--headless=new")
        if platform.system() == "Linux":
            args.extend(["--no-sandbox", "--disable-dev-shm-usage"])
        args.append("about:blank")
        self.proc = subprocess.Popen(args, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        try:
            self._wait_http(f"http://127.0.0.1:{self.port}/json/version")
        except Exception:
            if self.proc and self.proc.poll() not in (None, 0):
                raise RuntimeError("浏览器启动失败，退出码: " + str(self.proc.returncode))
            raise
        self._connect_page()

    def _ensure(self):
        if not self.port or not self._port_alive(self.port) or not self.ws:
            self.start(self.headless)

    def _wait_ready(self, timeout=15):
        end = time.time() + timeout
        while time.time() < end:
            try:
                if self._eval("document.readyState") == "complete":
                    return
            except Exception:
                pass
            time.sleep(0.2)

    def open(self, url, headless=False):
        parsed = urllib.parse.urlparse(str(url or "").strip())
        if parsed.scheme not in ("http", "https"):
            raise ValueError("只允许 http/https URL")
        self.start(headless)
        target = parsed.geturl()
        for attempt in range(2):
            out = self._send("Page.navigate", {"url": target})
            error = (out or {}).get("errorText") or ""
            if not error:
                break
            if attempt == 0:
                time.sleep(0.6)
                continue
            raise RuntimeError("页面打开失败: " + error)
        time.sleep(0.5)
        self._wait_ready()
        href = self._eval("location.href")
        if str(href or "").startswith("chrome-error://"):
            raise RuntimeError("页面打开失败: 浏览器错误页")
        return {"url": href, "title": self._eval("document.title")}

    def title(self):
        self._ensure()
        return {"url": self._eval("location.href"), "title": self._eval("document.title")}

    def screenshot(self):
        self._ensure()
        self._wait_ready()
        out = self._send("Page.captureScreenshot", {"format": "png"})
        return {"format": "png", "image_base64": out.get("data", "")}

    def click(self, selector):
        self._ensure()
        selector = str(selector or "").strip()
        if not selector:
            raise ValueError("selector 不能为空")
        pos = self._eval(
            "(() => { const el=document.querySelector(" + json.dumps(selector) + ");"
            " if(!el) return {ok:false,error:'元素不存在'};"
            " el.scrollIntoView({block:'center',inline:'center'});"
            " const r=el.getBoundingClientRect();"
            " return {ok:true,x:r.left+r.width/2,y:r.top+r.height/2}; })()"
        )
        if not pos or not pos.get("ok"):
            raise ValueError((pos or {}).get("error", "元素不存在"))
        x, y = pos["x"], pos["y"]
        self._send("Input.dispatchMouseEvent", {"type": "mouseMoved", "x": x, "y": y})
        self._send("Input.dispatchMouseEvent", {"type": "mousePressed", "x": x, "y": y, "button": "left", "clickCount": 1})
        self._send("Input.dispatchMouseEvent", {"type": "mouseReleased", "x": x, "y": y, "button": "left", "clickCount": 1})
        return {"selector": selector, "x": x, "y": y}

    def type_text(self, selector, text, clear=True, submit=False):
        self._ensure()
        selector = str(selector or "").strip()
        if not selector:
            raise ValueError("selector 不能为空")
        ok = self._eval(
            "(() => { const el=document.querySelector(" + json.dumps(selector) + ");"
            " if(!el) return false; el.focus();"
            " if (" + ("true" if clear else "false") + ") { if (typeof el.select === 'function') el.select(); else if (el.isContentEditable) document.execCommand('selectAll'); }"
            " return true; })()"
        )
        if not ok:
            raise ValueError("元素不存在")
        self._send("Input.insertText", {"text": str(text)})
        if submit:
            self.press("Enter")
        return {"selector": selector, "length": len(str(text)), "submitted": bool(submit)}

    def wait(self, selector=None, url=None, timeout_ms=5000):
        self._ensure()
        selector = str(selector or "").strip()
        url = str(url or "").strip()
        if not selector and not url:
            raise ValueError("selector 或 url 至少填写一个")
        timeout_ms = max(0, min(int(timeout_ms or 5000), 60000))
        start = time.time()
        last = {}
        while (time.time() - start) * 1000 < timeout_ms:
            try:
                href = self._eval("location.href")
                url_ok = (not url) or (url in str(href or ""))
                sel_ok = True
                info = {}
                if selector:
                    info = self._eval(
                        "(() => { const el=document.querySelector(" + json.dumps(selector) + ");"
                        " if(!el) return {ok:false};"
                        " const r=el.getBoundingClientRect(); const s=getComputedStyle(el);"
                        " return {ok:true, visible: r.width>0 && r.height>0 && s.display!=='none' && s.visibility!=='hidden',"
                        " text: (el.innerText || el.textContent || '').trim().slice(0,200)}; })()"
                    ) or {}
                    sel_ok = bool(info.get("ok")) and bool(info.get("visible", True))
                last = {"url": href, "selector_found": sel_ok, "visible": bool(info.get("visible", sel_ok))}
                if url_ok and sel_ok:
                    return {
                        "url": href,
                        "title": self._eval("document.title"),
                        "selector": selector,
                        "urlMatched": url_ok,
                        "selectorFound": sel_ok,
                        "elapsed_ms": int((time.time() - start) * 1000),
                        "text": info.get("text", ""),
                    }
            except Exception as exc:
                last = {"error": str(exc)[:200]}
            time.sleep(0.2)
        raise TimeoutError("等待超时: " + json.dumps({"selector": selector, "url": url, "last": last}, ensure_ascii=False))

    def text(self, selector):
        self._ensure()
        selector = str(selector or "").strip()
        if not selector:
            raise ValueError("selector 不能为空")
        out = self._eval(
            "(() => { const el=document.querySelector(" + json.dumps(selector) + ");"
            " if(!el) return null;"
            " return (el.innerText || el.textContent || '').trim(); })()"
        )
        if out is None:
            raise ValueError("元素不存在")
        text = str(out)
        return {"selector": selector, "text": text[:4000], "length": len(text), "truncated": len(text) > 4000}

    def value(self, selector):
        self._ensure()
        selector = str(selector or "").strip()
        if not selector:
            raise ValueError("selector 不能为空")
        out = self._eval(
            "(() => { const el=document.querySelector(" + json.dumps(selector) + ");"
            " if(!el) return null;"
            " if ('value' in el) return String(el.value ?? '');"
            " return (el.innerText || el.textContent || '').trim(); })()"
        )
        if out is None:
            raise ValueError("元素不存在")
        return {"selector": selector, "value": str(out)[:4000]}

    def select(self, selector, value=None, label=None, index=None):
        self._ensure()
        selector = str(selector or "").strip()
        if not selector:
            raise ValueError("selector 不能为空")
        if value is None and label is None and index is None:
            raise ValueError("value / label / index 至少填写一个")
        out = self._eval(
            "(() => { const el=document.querySelector(" + json.dumps(selector) + ");"
            " if(!el || !el.options) return {ok:false,error:'下拉元素不存在'};"
            " const opts=[...el.options];"
            " let opt=null;"
            " const val=" + json.dumps("" if value is None else str(value)) + ";"
            " const lab=" + json.dumps("" if label is None else str(label)) + ";"
            " const idx=" + json.dumps(None if index is None else int(index)) + ";"
            " if (val) opt=opts.find(o=>o.value===val);"
            " if (!opt && lab) opt=opts.find(o=>(o.textContent||'').trim()===lab);"
            " if (!opt && idx !== null) opt=opts[idx];"
            " if (!opt) return {ok:false,error:'选项不存在',options:opts.slice(0,30).map(o=>({value:o.value,text:(o.textContent||'').trim()}))};"
            " el.value=opt.value;"
            " el.dispatchEvent(new Event('input',{bubbles:true}));"
            " el.dispatchEvent(new Event('change',{bubbles:true}));"
            " return {ok:true,value:el.value,text:(opt.textContent||'').trim()}; })()"
        ) or {}
        if not out.get("ok"):
            raise ValueError(out.get("error", "选择失败"))
        return {"selector": selector, "value": out.get("value", ""), "text": out.get("text", "")}

    def press(self, key):
        self._ensure()
        key = str(key or "").strip()
        table = {
            "Enter": ("Enter", 13, "\r"),
            "Tab": ("Tab", 9, ""),
            "Escape": ("Escape", 27, ""),
            "Backspace": ("Backspace", 8, ""),
            "Delete": ("Delete", 46, ""),
            "ArrowUp": ("ArrowUp", 38, ""),
            "ArrowDown": ("ArrowDown", 40, ""),
            "ArrowLeft": ("ArrowLeft", 37, ""),
            "ArrowRight": ("ArrowRight", 39, ""),
            "Space": ("Space", 32, " "),
        }
        if key not in table:
            raise ValueError("不支持的按键: " + key)
        code, vk, text = table[key]
        params = {"key": key, "code": code, "windowsVirtualKeyCode": vk, "nativeVirtualKeyCode": vk}
        down = dict(params, type="keyDown")
        if text:
            down["text"] = text
        self._send("Input.dispatchKeyEvent", down)
        self._send("Input.dispatchKeyEvent", dict(params, type="keyUp"))
        return {"key": key}

    def close(self):
        try:
            if self.ws:
                self.ws.close()
        except Exception:
            pass
        self.ws = None
        if self.proc and self.proc.poll() is None:
            try:
                if platform.system() == "Windows":
                    subprocess.run(["taskkill", "/PID", str(self.proc.pid), "/T", "/F"],
                                   stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=5)
                else:
                    self.proc.terminate()
            except Exception:
                pass
        self.proc = None
        self.port = None
        self._kill_profile_processes()


class HiveDeviceAgent:
    def __init__(self, server, token, interval=10):
        self.server = server.rstrip("/")
        self.token = token
        self.interval = interval
        self.device_id = ""
        self.running = True
        self.browser = BrowserSession()
        atexit.register(self.browser.close)

    def api(self, path, method="GET", payload=None, timeout=30):
        data = None
        headers = {"Authorization": "Bearer " + self.token, "Accept": "application/json"}
        if payload is not None:
            data = json.dumps(payload, ensure_ascii=False).encode("utf-8")
            headers["Content-Type"] = "application/json"
        req = urllib.request.Request(self.server + path, data=data, headers=headers, method=method)
        with urllib.request.urlopen(req, timeout=timeout) as resp:
            body = resp.read().decode("utf-8")
        return json.loads(body) if body else {}

    def heartbeat(self):
        payload = {
            "platform": platform.system() + " " + platform.release(),
            "version": VERSION,
            "capabilities": CAPABILITIES,
        }
        out = self.api("/api/device/heartbeat", "POST", payload, timeout=15)
        dev = out.get("device") or {}
        if dev.get("id"):
            self.device_id = dev["id"]
        return out

    def heartbeat_loop(self):
        while self.running:
            try:
                self.heartbeat()
            except Exception as e:
                print("[device] heartbeat failed:", str(e)[:160], flush=True)
            time.sleep(self.interval)

    def execute(self, job):
        kind = (job.get("kind") or "").strip()
        payload = job.get("payload") or {}
        check_confirmation(kind, payload)
        if kind == "ping":
            return {"pong": True, "device": self.device_id, "time": int(time.time())}
        if kind == "echo":
            return {"echo": payload}
        if kind == "system_info":
            return {
                "platform": platform.platform(),
                "system": platform.system(),
                "release": platform.release(),
                "machine": platform.machine(),
                "hostname": socket.gethostname(),
                "user": os.environ.get("USERNAME") or os.environ.get("USER") or "",
                "python": sys.version.split()[0],
                "cwd": os.getcwd(),
                "capabilities": CAPABILITIES,
            }
        if kind == "list_dir":
            resolved = resolve_path(payload.get("path"))
            items = []
            for p in sorted(resolved.iterdir(), key=lambda x: (not x.is_dir(), x.name.lower()))[:200]:
                try:
                    st = p.stat()
                    items.append({
                        "name": p.name,
                        "is_dir": p.is_dir(),
                        "size": st.st_size if p.is_file() else 0,
                    })
                except Exception:
                    continue
            return {"path": str(resolved), "items": items}
        if kind == "read_file":
            resolved = resolve_path(payload.get("path"))
            if not resolved.is_file():
                raise ValueError("不是文件: " + str(resolved))
            max_bytes = 262144
            size = resolved.stat().st_size
            with resolved.open("rb") as fh:
                data = fh.read(max_bytes)
            truncated = size > len(data)
            if b"\x00" in data[:4096]:
                raise ValueError("暂不支持读取二进制文件")
            text = data.decode("utf-8", errors="replace")
            return {
                "path": str(resolved),
                "size": size,
                "truncated": truncated,
                "text": text,
            }
        if kind == "write_file":
            resolved = resolve_path(payload.get("path"), must_exist=False)
            if resolved.exists() and not resolved.is_file():
                raise ValueError("目标不是文件: " + str(resolved))
            if not resolved.parent.exists() or not resolved.parent.is_dir():
                raise FileNotFoundError("父目录不存在: " + str(resolved.parent))
            content = payload.get("content")
            if not isinstance(content, str):
                raise ValueError("content 必须是字符串")
            data = content.encode("utf-8")
            max_bytes = get_action("write_file").get("max_bytes", 262144)
            if len(data) > max_bytes:
                raise ValueError("写入内容超过上限: " + str(max_bytes) + " bytes")
            existed = resolved.exists()
            resolved.write_text(content, encoding="utf-8", newline="")
            return {
                "path": str(resolved),
                "bytes": len(data),
                "existed": existed,
            }
        if kind == "screenshot":
            from PIL import ImageGrab
            img = ImageGrab.grab()
            buf = io.BytesIO()
            img.save(buf, format="PNG")
            return {
                "format": "png",
                "size": list(img.size),
                "image_base64": base64.b64encode(buf.getvalue()).decode("ascii"),
            }
        if kind == "open_app":
            return open_app(payload.get("name") or "")
        if kind == "browser_open":
            return self.browser.open(payload.get("url"), bool(payload.get("headless", False)))
        if kind == "browser_title":
            return self.browser.title()
        if kind == "browser_screenshot":
            return self.browser.screenshot()
        if kind == "browser_click":
            return self.browser.click(payload.get("selector"))
        if kind == "browser_type":
            return self.browser.type_text(
                payload.get("selector"),
                payload.get("text", ""),
                bool(payload.get("clear", True)),
                bool(payload.get("submit", False)),
            )
        if kind == "browser_wait":
            return self.browser.wait(
                payload.get("selector"),
                payload.get("url"),
                payload.get("timeout_ms", 5000),
            )
        if kind == "browser_text":
            return self.browser.text(payload.get("selector"))
        if kind == "browser_value":
            return self.browser.value(payload.get("selector"))
        if kind == "browser_select":
            return self.browser.select(
                payload.get("selector"),
                payload.get("value"),
                payload.get("label"),
                payload.get("index"),
            )
        if kind == "browser_press":
            return self.browser.press(payload.get("key"))
        if kind == "browser_close":
            self.browser.close()
            return {"closed": True}
        if kind == "freefall_task":
            return self.freefall_task(payload)
        raise ValueError("未知动作: " + kind)

    # ---- Freefall：整屏电脑操作（内置，client 自己拉起 brain） ----

    def freefall_dir(self):
        env = os.environ.get("HIVE_FREEFALL_DIR")
        if env and Path(env).exists():
            return Path(env)
        here = Path(sys.executable if getattr(sys, "frozen", False) else __file__).resolve()
        for base in (here.parent, here.parent.parent, here.parent.parent.parent):
            cand = base / "freefall"
            if (cand / "bin" / "freefall-windows.exe").exists():
                return cand
        return None

    def freefall_config(self):
        """从蜂巢取当前视觉模型（base_url / key / model），缓存 5 分钟。"""
        now = time.time()
        cached = getattr(self, "_ff_cfg", None)
        if cached and now - cached[0] < 300:
            return cached[1]
        out = self.api("/api/device/freefall-config", "GET", timeout=20)
        model = out.get("model") or {}
        if not model.get("base_url") or not model.get("api_key") or not model.get("model"):
            raise RuntimeError("蜂巢没有可用的视觉模型配置")
        self._ff_cfg = (now, model)
        return model

    def write_freefall_config(self, model):
        cfg_dir = Path.home() / ".config" / "freefall"
        cfg_dir.mkdir(parents=True, exist_ok=True)
        path = cfg_dir / "config.toml"
        text = (
            'provider = "openai-compatible:%s"\n'
            'decider = "structured:openai-compatible:%s"\n'
            'max_seconds = 170\n\n'
            '[base_urls]\n'
            '"openai-compatible" = "%s"\n'
        ) % (model.get("model"), model.get("model"), str(model.get("base_url")).rstrip("/"))
        old = path.read_text(encoding="utf-8") if path.exists() else ""
        if old != text:
            if old:
                try:
                    (cfg_dir / "config.toml.hive.bak").write_text(old, encoding="utf-8")
                except Exception:
                    pass
            path.write_text(text, encoding="utf-8")

    def freefall_task(self, payload):
        base = self.freefall_dir()
        if not base:
            raise RuntimeError("未找到内置 Freefall（freefall/bin/freefall-windows.exe）")
        exe = base / "bin" / "freefall-windows.exe"
        py = base / "brain" / "python" / "python.exe"
        if not exe.exists() or not py.exists():
            raise RuntimeError("内置 Freefall 文件不完整，请重新安装 Hive 桌面端")
        task = str((payload or {}).get("task") or "").strip()
        if not task:
            raise ValueError("freefall_task 需要 task")
        try:
            seconds = int((payload or {}).get("seconds") or 120)
        except Exception:
            seconds = 120
        seconds = max(15, min(seconds, 180))
        app = str((payload or {}).get("app") or "").strip()
        mode = "background" if app else "drive"
        model = self.freefall_config()
        self.write_freefall_config(model)
        env = os.environ.copy()
        env["OPENAI_COMPATIBLE_API_KEY"] = str(model.get("api_key") or "")
        env["FREEFALL_EXIT_WITH_APP"] = "1"
        args = [str(exe), "--brain", "ws://127.0.0.1:8765/v1/session", "--text", task,
                "--mode", mode, "--seconds", str(seconds), "--yes"]
        if app:
            args += ["--private", app]
        started = time.time()
        try:
            proc = subprocess.run(args, cwd=str(base), env=env, capture_output=True, text=True,
                                  encoding="utf-8", errors="replace", timeout=seconds + 120)
            out = (proc.stdout or "").strip()
            err = (proc.stderr or "").strip()
            return {
                "ok": proc.returncode == 0,
                "exit_code": proc.returncode,
                "mode": mode,
                "seconds": round(time.time() - started, 1),
                "output": out[-4000:],
                "stderr": err[-1500:],
            }
        except subprocess.TimeoutExpired:
            return {"ok": False, "exit_code": -1, "mode": mode,
                    "seconds": round(time.time() - started, 1), "output": "", "stderr": "Freefall 超时未结束，已终止"}

    def report(self, job_id, status, result=None, error=""):
        payload = {"jobId": job_id, "status": status, "result": result, "error": error}
        return self.api("/api/device/result", "POST", payload, timeout=30)

    def poll_once(self, wait=20):
        out = self.api("/api/device/poll?wait=" + str(int(wait)), "GET", timeout=wait + 15)
        return out.get("job")

    def run(self):
        try:
            self.heartbeat()
        except Exception as e:
            print("[device] initial heartbeat failed:", str(e)[:160], flush=True)
        threading.Thread(target=self.heartbeat_loop, daemon=True).start()
        print("[device] started:", self.server, flush=True)
        while self.running:
            try:
                job = self.poll_once(20)
                if not job:
                    continue
                jid = job.get("id") or ""
                print("[device] job:", jid, job.get("kind"), flush=True)
                try:
                    result = self.execute(job)
                    self.report(jid, "done", result=result)
                    print("[device] done:", jid, flush=True)
                except Exception as e:
                    err = str(e)[:400]
                    self.report(jid, "failed", error=err)
                    print("[device] failed:", jid, err, flush=True)
            except KeyboardInterrupt:
                break
            except Exception as e:
                print("[device] poll failed:", str(e)[:160], flush=True)
                time.sleep(2)
        self.running = False
        print("[device] stopped", flush=True)


def main():
    parser = argparse.ArgumentParser(description="Hive local device agent")
    parser.add_argument("--server", default=os.environ.get("HIVE_SERVER", "http://127.0.0.1"))
    parser.add_argument("--token", default=os.environ.get("HIVE_DEVICE_TOKEN", ""))
    parser.add_argument("--interval", type=int, default=10)
    parser.add_argument("--once", action="store_true", help="只执行一次心跳并退出")
    parser.add_argument("--self-test", action="store_true", help="本地动作自检，不连接云端")
    args = parser.parse_args()
    if args.self_test:
        print(json.dumps(run_self_test(), ensure_ascii=False, indent=2))
        return 0
    if not args.token:
        print("缺少设备 Token：请使用 --token 或 HIVE_DEVICE_TOKEN", file=sys.stderr)
        return 2
    agent = HiveDeviceAgent(args.server, args.token, args.interval)
    if args.once:
        out = agent.heartbeat()
        print(json.dumps(out, ensure_ascii=False, indent=2))
        return 0
    agent.run()
    return 0


def run_self_test():
    agent = HiveDeviceAgent("http://127.0.0.1", "")
    results = {}

    def check(name, payload=None):
        try:
            out = agent.execute({"kind": name, "payload": payload or {}})
            if name == "screenshot":
                out = {"ok": True, "bytes": len(out.get("image_base64", ""))}
            elif name == "list_dir":
                items = out.get("items") or []
                out = {"path": out.get("path"), "count": len(items), "items": items[:5]}
            results[name] = {"ok": True, "result": out}
        except Exception as exc:
            results[name] = {"ok": False, "error": str(exc)}

    check("ping")
    check("system_info")
    check("echo", {"text": "hive"})
    check("list_dir", {"path": str(Path.home())})

    fd, tmp = tempfile.mkstemp(prefix="hive-self-test-", suffix=".txt", text=True)
    try:
        with os.fdopen(fd, "w", encoding="utf-8") as fh:
            fh.write("hive self test")
        check("write_file", {"path": tmp, "content": "hive self test", "confirm": True})
        check("read_file", {"path": tmp})
    finally:
        try:
            os.unlink(tmp)
        except OSError:
            pass

    try:
        import PIL  # noqa: F401
        results["screenshot"] = {"ok": True, "result": {"available": True}}
    except Exception as exc:
        results["screenshot"] = {"ok": False, "error": "Pillow 未安装: " + str(exc)}
    return {"version": VERSION, "capabilities": CAPABILITIES, "results": results}


if __name__ == "__main__":
    raise SystemExit(main())
