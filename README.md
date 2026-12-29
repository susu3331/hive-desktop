# Hive Desktop

蜂巢桌面端壳：Tauri 2 + 本地 Python sidecar + 云端蜂巢。

## 当前范围

- 主窗口直接加载云端蜂巢（同源 Cookie 登录态）
- 托盘常驻：显示主窗口、悬浮窗、设备设置、测试通知、切换开机自启、检查更新、退出
- 悬浮窗：`/?mode=float`，透明、置顶、无任务栏，展示会话/运行中/排队
- 设备设置窗口：保存云端地址与设备 Token，自动启动/重启 sidecar
- sidecar：`sidecar/device_agent.py`，支持 `ping`、`system_info`、`echo`、`list_dir`、`read_file`、`write_file`、`screenshot`，以及基于本机 Edge/Chrome CDP 的 `browser_open`、`browser_title`、`browser_screenshot`、`browser_click`、`browser_type`、`browser_wait`、`browser_text`、`browser_value`、`browser_select`、`browser_press`、`browser_close`
- 权限策略：`sidecar/policy.py`，动作白名单 + 用户目录/临时目录限制；`write_file` 为高风险动作，必须携带 `confirm: true` 才能执行；`run_command` 仍默认禁用

## 目录

```text
desktop/
├─ sidecar/device_agent.py     # 本地执行器（MVP）
└─ src-tauri/
   ├─ src/main.rs              # 托盘、窗口、sidecar 生命周期
   ├─ ui/settings.html         # 本地设备设置页
   ├─ capabilities/default.json
   ├─ icons/
   └─ tauri.conf.json
```

## 本地运行

需要 Node.js、Rust、Tauri 系统依赖。

先做 sidecar 自检（不连接云端）：

```bash
python desktop/sidecar/device_agent.py --self-test
```

```bash
cd desktop/src-tauri
npx --yes @tauri-apps/cli@2 dev
```

> 首次运行不会自动启动 sidecar，需在托盘「设备设置」中填入：
> - 云端地址：`http://60.204.204.95`
> - 设备 Token：在蜂巢「任务 → 设备节点」中创建后复制

也可通过环境变量覆盖：

```bash
HIVE_SERVER=http://60.204.204.95 HIVE_DEVICE_TOKEN=dev_xxx npx tauri dev
```

## Windows 打包

先打包本地 sidecar：

```bat
cd desktop\sidecar
build_windows.bat
```

脚本会自动安装 Pillow、websocket-client 与 PyInstaller，生成 `desktop\sidecar\dist\device_agent.exe`。开发时 `find_sidecar` 会优先找 exe；正式安装包需要把该 exe 作为资源放进 `resources/sidecar/`（或调整 `tauri.conf.json` 的 `bundle.resources`）。

再打包桌面端：

```bash
cd desktop/src-tauri
npx --yes @tauri-apps/cli@2 build --bundles nsis
```

> Windows 默认构建如果同时打 MSI，会下载 WiX 工具链；网络超时会报 `failed to bundle project: timeout: global`。本项目固定只打 NSIS，避免依赖 WiX。

## sidecar 自动更新

桌面端启动 3 秒后会静默检查 `{server}/desktop/sidecar.json`，托盘和「设备设置」里也有「检查更新」按钮。发现更高版本时：

1. 下载 `{server}/desktop/device_agent.exe`
2. 校验 `sha256`（清单提供时）
3. 停掉当前 sidecar
4. 把新 exe 放到本机应用数据目录 `sidecar/device_agent.exe`（不覆盖安装目录，避免权限问题）
5. 写入 `sidecar/version.txt`，再启动 sidecar

云端清单格式：

```json
{
  "version": "0.1.2",
  "url": "/desktop/device_agent.exe",
  "sha256": "可选的 64 位 SHA-256",
  "notes": "更新说明"
}
```

Windows 构建后生成清单：

```powershell
cd D:\hive-desktop\desktop
py -3.12 publish_sidecar.py
```

把生成的 `desktop\sidecar.json` 和 `desktop\sidecar\dist\device_agent.exe` 上传到云端：

```text
/root/hive/desktop/sidecar.json
/root/hive/desktop/device_agent.exe
```

之后客户端只需在托盘或设置页点「检查更新」，不用再下载/解压 zip。

## 桌面端自动更新

桌面端使用 Tauri Updater，首次需要安装 release 安装包；之后可直接在应用内更新。

本地发布流程（不依赖 GitHub）：

1. 在 `desktop/` 目录运行 `build_release.bat`。
2. 脚本会自动构建 NSIS 安装包、用 `updater.key` 签名，并生成 `hive-desktop-release-版本号.zip`。
3. 把该 zip 发给助手，由助手把安装包与 `latest.json` 上传到服务器 `/root/hive/desktop/`。
4. 客户端「设置 → 版本更新 → 桌面端」点击检查更新，下载、校验签名并安装。

更新地址当前配置为蜂巢服务器（不依赖 GitHub 访问）：

```text
http://60.204.204.95/desktop/latest.json
```

后续发布时，把构建出的 `latest.json` 和安装包上传到服务器 `/root/hive/desktop/`；客户端即可从该地址检查更新。由于当前使用 HTTP，配置中开启了 `dangerousInsecureTransportProtocol`，安装包仍会校验 Tauri 签名。

后续需要补充：

1. 安装包图标与 NSIS/MSI 配置
2. 权限代理层（工具白名单、UAC 提权、二次确认、审计）
