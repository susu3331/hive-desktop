import hashlib
import json
import os
import sys
import time
import urllib.request
from pathlib import Path

import paramiko


def main() -> int:
    root = Path(__file__).resolve().parents[1]
    version = json.loads((root / "package.json").read_text(encoding="utf-8"))["version"]
    nsis = root / "src-tauri" / "target" / "release" / "bundle" / "nsis"
    installers = sorted(nsis.glob("*_x64-setup.exe"), key=lambda p: p.stat().st_mtime, reverse=True)
    if not installers:
        print("installer not found in", nsis)
        return 1
    installer = installers[0]
    sig_path = Path(str(installer) + ".sig")
    if not sig_path.exists():
        print("signature not found:", sig_path)
        return 1

    signature = sig_path.read_text(encoding="utf-8").strip()
    url = f"http://60.204.204.95/desktop/{installer.name}"
    manifest = {
        "version": version,
        "notes": f"Hive desktop {version}",
        "pub_date": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
        "platforms": {
            "windows-x86_64": {
                "signature": signature,
                "url": url,
            }
        },
    }
    latest = root / "latest.json"
    latest.write_text(json.dumps(manifest, ensure_ascii=False, indent=2), encoding="utf-8")

    # sidecar 也随桌面端一起发布：版本号跟桌面端一致，避免 app_data 里的旧副本
    # 把升级后的能力列表盖回去。
    sidecar_exe = root / "sidecar" / "dist" / "device_agent.exe"
    sidecar_manifest = root / "sidecar.json"
    if sidecar_exe.exists():
        digest = hashlib.sha256(sidecar_exe.read_bytes()).hexdigest()
        sidecar_manifest.write_text(json.dumps({
            "version": version,
            "url": "/desktop/device_agent.exe",
            "sha256": digest,
            "notes": f"Hive desktop {version} 的本地执行器",
        }, ensure_ascii=False, indent=2), encoding="utf-8")
    else:
        print("sidecar exe not found, skip sidecar manifest:", sidecar_exe)
        sidecar_manifest = None

    host = os.environ.get("HIVE_SSH_HOST", "60.204.204.95")
    user = os.environ.get("HIVE_SSH_USER", "root")
    password = os.environ.get("HIVE_SSH_PASSWORD", "")
    if not password:
        print("HIVE_SSH_PASSWORD is empty")
        return 1

    client = paramiko.SSHClient()
    client.set_missing_host_key_policy(paramiko.AutoAddPolicy())
    client.connect(host, 22, user, password, timeout=30)
    sftp = client.open_sftp()
    remote_dir = "/root/hive/desktop"
    stamp = time.strftime("%Y%m%d_%H%M%S")
    _, stdout, _ = client.exec_command(
        f"cp -a {remote_dir}/latest.json {remote_dir}/latest.json.bak_{stamp} 2>/dev/null || true"
    )
    stdout.read()

    uploads = [
        (installer, installer.name),
        (sig_path, sig_path.name),
        (latest, "latest.json"),
    ]
    if sidecar_manifest is not None:
        uploads.append((sidecar_exe, "device_agent.exe"))
        uploads.append((sidecar_manifest, "sidecar.json"))
    for local, remote_name in uploads:
        remote = f"{remote_dir}/{remote_name}"
        tmp = remote + ".new"
        sftp.put(str(local), tmp)
        _, out, err = client.exec_command(f"mv -f {tmp} {remote}")
        out.read()
        err_text = err.read().decode(errors="replace")
        if err_text.strip():
            print(err_text.strip())
    sftp.close()
    client.close()

    # Verify the published manifest over HTTP.
    with urllib.request.urlopen("http://60.204.204.95/desktop/latest.json", timeout=20) as r:
        published = json.loads(r.read().decode("utf-8"))
    print("published", published.get("version"), published["platforms"]["windows-x86_64"]["url"])
    return 0


if __name__ == "__main__":
    sys.exit(main())
