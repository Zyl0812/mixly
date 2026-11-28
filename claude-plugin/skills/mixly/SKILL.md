---
name: mixly
description: >
  Operate the local mixly CLI music player via shell commands: search Netease/QQ/Bilibili
  tracks, recommend one context-aware song from recent conversation and existing
  playlists, import local audio, manage playlists, and pause, resume or skip the active session.
  Use when the user asks to play or recommend music, says "推荐一首歌", "随便放一首",
  "不知道听什么", "用 mixly", "放首歌", "建歌单", "导入本地", or runs /mixly.
  Do not use for implementing mixly itself unless the user is coding the player.
allowed-tools:
  - Bash(mixly *)
  - PowerShell(mixly *)
---

# 用 Mixly 操作音乐

- **点歌**　用 `mixly search "<歌名和歌手>" --json`，从成功的平台选择匹配版本，原样传入 `mixly play <platform> "<id>"`。在后台启动播放，用 `mixly status --json` 核对实际曲目。该命令在无播放时输出为空。
- **暂停、继续、下一首**　分别执行 `mixly control pause --json`、`mixly control resume --json`、`mixly control next --json`。三者也能控制用户已打开的 TUI。暂停和继续可以重复执行，顺序队列到末尾会返回 `at_end`。
- **歌单与本地文件**　用 `mixly playlist show "<歌单>" --json` 取得歌曲下标，增删或调序后再核对。加歌用搜索结果的 `platform` 和 `id`。本地导入用 `mixly local import "<路径>" --playlist "<已有歌单>"`。
- **随机推荐**　结合最近对话和已有歌单选择一首歌，按歌名与歌手核实版本。推荐步骤和版本偏好见[歌曲推荐](references/agent-cli.md#歌曲推荐)。
- **B 站分 P**　用户指定 B 站时使用该平台。需要播放特定分 P 时，先用 `mixly parts "<BV号或URL>" --json`，将对应的 `:pN` 完整 ID 传给 `play`。非交互模式传入裸 BV 号会顺序连播全部分 P。

同一配置目录只运行一个播放会话。通过 CLI 操作现有会话，交互式 TUI 由用户打开。需要登录时，运行 `mixly login --platform <平台>` 并让用户本人扫码，凭证保留在本机。

Windows 找不到命令时检查 `$env:LOCALAPPDATA\Programs\mixly\mixly.exe` 和 `~\.cargo\bin\mixly.exe`。平台结果、退出码、状态字段和故障处理见[机器可读接口](references/agent-cli.md)。
