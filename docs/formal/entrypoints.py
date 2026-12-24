#!/usr/bin/env python3
"""Print a source index of statically declared product commands as Markdown."""

from pathlib import Path
import re
import subprocess

ROOT = Path(__file__).resolve().parents[2]


def source(path):
    return (ROOT / path).read_text(encoding="utf-8")


def display(title, items):
    print(f"## {title}（{len(items)}）\n")
    print("\n".join(f"- {entry}" for entry in items))
    print()


def protocol_messages():
    path = "proto/omt_v3.proto"
    body = re.search(r"^enum MsgType \{(.*?)^\}", source(path), re.M | re.S)[1]
    return [f"`{name}`（{number}）" for name, number in re.findall(r"^\s*(TYPE_\w+)\s*=\s*(\d+)", body, re.M)]


def http_routes():
    path = "crates/omts/src/server.rs"
    text = source(path)
    start = text.index("pub fn create_router(")
    end = text.index("\n}", start)
    routes = []
    matches = list(re.finditer(r'\.route\(\s*"([^"]+)"\s*,', text[start:end]))
    for index, match in enumerate(matches):
        next_route = start + matches[index + 1].start() if index + 1 < len(matches) else end
        methods = re.findall(
            r"\b(get|post|put|patch|delete|head|options)\(\s*([:\w]+)",
            text[start + match.end():next_route],
        )
        label = " · ".join(f"{verb.upper()} `{handler}`" for verb, handler in methods)
        line = text.count("\n", 0, start + match.start()) + 1
        routes.append(f"`{match[1]}`（{label or '见源码'}） {path}:{line}")
    return routes


def native_commands(path):
    text = source(path)
    match = re.search(r"^\s*\.invoke_handler\((?:[\w:]+\()?tauri::generate_handler!\[\n(.*?)^\s*\]\)", text, re.M | re.S)
    return [f"`{name}`" for name in re.findall(r"^\s*([:\w]+),\s*(?://[^\n]*)?$", match[1], re.M)]


def cli_commands():
    path = "crates/omtc/src/main.rs"
    text = source(path)
    arms = re.findall(r"^    match args\[1\]\.as_str\(\) \{\n(.*?)^    \}", text, re.M | re.S)
    commands = set()
    for arm in arms:
        for names in re.findall(r'^        ("[\w-]+"(?: \| "[\w-]+")*) =>', arm, re.M):
            commands.update(re.findall(r'"([^"]+)"', names))
    return [f"`{name}`" for name in sorted(commands)]


def frontend_actions():
    paths = subprocess.check_output(["git", "ls-files", "-z", "web/src"], cwd=ROOT).decode().split("\0")
    actions = {}
    for path in paths:
        if not path.endswith((".html", ".js")) or "/vendor/" in path:
            continue
        for name in re.findall(r"""\bdata-act=["']([\w-]+)["']""", source(path)):
            actions.setdefault(name, set()).add(Path(path).name)
    return [f"`{name}`（{', '.join(sorted(paths))}）" for name, paths in sorted(actions.items())]


if __name__ == "__main__":
    print("# 源码指令索引\n")
    print("索引来自仓内静态声明。运行时注册、协议字段、计时器、异常和事件回调见状态转换清单及各入口源码。\n")
    display("WebSocket 消息枚举", protocol_messages())
    display("HTTP 路由声明", http_routes())
    display("omtn 桌面 IPC", native_commands("crates/omtn-desktop/src/main.rs"))
    display("omtn 移动 IPC", native_commands("crates/omtn-android/src/lib.rs"))
    display("omtc 顶层命令与别名", cli_commands())
    display("omta 静态 data-act 值", frontend_actions())
