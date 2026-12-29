#!/usr/bin/env python3
"""生成 sidecar 更新清单（在 Windows 构建出 device_agent.exe 后运行）。

用法：
    py -3.12 publish_sidecar.py

生成 sidecar.json，然后把它和 sidecar/dist/device_agent.exe 一起上传到云端：
    /root/hive/desktop/sidecar.json
    /root/hive/desktop/device_agent.exe
"""
import hashlib
import json
import re
from pathlib import Path

ROOT = Path(__file__).resolve().parent
EXE = ROOT / "sidecar" / "dist" / "device_agent.exe"
AGENT = ROOT / "sidecar" / "device_agent.py"


def main():
    if not EXE.is_file():
        raise SystemExit("找不到 sidecar/dist/device_agent.exe，请先运行 build_windows.bat")
    m = re.search(r'^VERSION\s*=\s*"([^"]+)"', AGENT.read_text(encoding="utf-8"), re.M)
    version = m.group(1) if m else "0.0.0"
    digest = hashlib.sha256(EXE.read_bytes()).hexdigest()
    manifest = {
        "version": version,
        "url": "/desktop/device_agent.exe",
        "sha256": digest,
        "notes": f"Hive sidecar {version}",
    }
    out = ROOT / "sidecar.json"
    out.write_text(json.dumps(manifest, ensure_ascii=False, indent=2), encoding="utf-8")
    print(json.dumps(manifest, ensure_ascii=False, indent=2))
    print("已生成:", out)


if __name__ == "__main__":
    main()
