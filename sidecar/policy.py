"""Hive 本地执行器权限策略（MVP）

原则：
- 只允许显式注册的动作
- 默认只读；高风险动作默认禁用，必须显式启用并要求二次确认
- 文件访问限制在用户目录与临时目录
- 不提供任意 shell
"""
from pathlib import Path
import tempfile

# 动作注册表：enabled=False 表示当前版本不开放
ACTIONS = {
    "ping": {"risk": "low", "confirm": False, "enabled": True},
    "system_info": {"risk": "low", "confirm": False, "enabled": True},
    "echo": {"risk": "low", "confirm": False, "enabled": True},
    "list_dir": {"risk": "low", "confirm": False, "enabled": True},
    "read_file": {"risk": "medium", "confirm": False, "enabled": True, "max_bytes": 262144},
    "screenshot": {"risk": "medium", "confirm": False, "enabled": True},
    "open_app": {"risk": "medium", "confirm": False, "enabled": True},
    "browser_open": {"risk": "medium", "confirm": False, "enabled": True},
    "browser_title": {"risk": "low", "confirm": False, "enabled": True},
    "browser_screenshot": {"risk": "medium", "confirm": False, "enabled": True},
    "browser_click": {"risk": "medium", "confirm": False, "enabled": True},
    "browser_type": {"risk": "medium", "confirm": False, "enabled": True},
    "browser_wait": {"risk": "low", "confirm": False, "enabled": True},
    "browser_text": {"risk": "low", "confirm": False, "enabled": True},
    "browser_value": {"risk": "low", "confirm": False, "enabled": True},
    "browser_select": {"risk": "medium", "confirm": False, "enabled": True},
    "browser_press": {"risk": "low", "confirm": False, "enabled": True},
    "browser_close": {"risk": "low", "confirm": False, "enabled": True},
    # 整屏电脑操作（内置 Freefall：看屏幕、动鼠标键盘）
    "freefall_task": {"risk": "high", "confirm": False, "enabled": True, "max_seconds": 180},
    # 高风险动作：需要用户二次确认后才允许执行
    "write_file": {"risk": "high", "confirm": True, "enabled": True, "max_bytes": 262144},
    "run_command": {"risk": "critical", "confirm": True, "enabled": False},
}

ALLOWED_ROOTS = [
    Path.home().resolve(),
    Path(tempfile.gettempdir()).resolve(),
]


def enabled_actions():
    return [name for name, meta in ACTIONS.items() if meta.get("enabled")]


def get_action(kind):
    kind = (kind or "").strip()
    meta = ACTIONS.get(kind)
    if not meta:
        raise ValueError("未知动作: " + kind)
    if not meta.get("enabled"):
        raise PermissionError("动作未启用: " + kind)
    return meta


def check_confirmation(kind, payload):
    meta = get_action(kind)
    if meta.get("confirm") and not (payload or {}).get("confirm"):
        raise PermissionError("动作需要二次确认: " + kind)
    return meta


def resolve_path(raw, must_exist=True):
    text = str(raw or "").strip()
    target = Path(text).expanduser() if text else Path.home()
    resolved = target.resolve()
    if not any(resolved == root or root in resolved.parents for root in ALLOWED_ROOTS):
        raise PermissionError("仅允许访问用户目录或临时目录")
    if must_exist and not resolved.exists():
        raise FileNotFoundError("路径不存在: " + str(resolved))
    return resolved
