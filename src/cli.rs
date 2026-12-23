use clap::{Parser, Subcommand, ValueEnum};

use crate::skill::SkillAgent;

#[derive(Debug, Parser)]
#[command(
    name = "mixly",
    version,
    about = "轻量 CLI/TUI 音乐播放器（网易云 + QQ + B站 + 本地文件）"
)]
pub struct Cli {
    /// 代理地址（如 socks5://host:port 或 http://...）。优先于配置文件与环境变量。
    #[arg(long, global = true)]
    pub proxy: Option<String>,

    /// 在线平台搜索时优先的平台（覆盖配置文件）。qq | netease | bilibili
    #[arg(long, global = true, value_enum)]
    pub prefer: Option<PreferArg>,

    #[command(subcommand)]
    pub command: Commands,
}

#[derive(Debug, Clone, ValueEnum)]
pub enum PlatformArg {
    Netease,
    Qq,
    /// Bilibili 视频音频（需扫码登录）
    Bilibili,
    /// 本地音乐库
    Local,
    All,
}

/// 在线平台优先侧（与配置 general.preferred_platform 对应）
#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum PreferArg {
    Qq,
    Netease,
    Bilibili,
}

impl PreferArg {
    pub fn to_platform(self) -> crate::models::Platform {
        match self {
            Self::Qq => crate::models::Platform::Qq,
            Self::Netease => crate::models::Platform::Netease,
            Self::Bilibili => crate::models::Platform::Bilibili,
        }
    }
}

impl PlatformArg {
    /// 在线平台列表；`all` 时按 `prefer` 排序。不含 local（本地库单独查）。
    pub fn as_online_platforms(
        &self,
        prefer: crate::models::Platform,
    ) -> Vec<crate::models::Platform> {
        match self {
            Self::Netease => vec![crate::models::Platform::Netease],
            Self::Qq => vec![crate::models::Platform::Qq],
            Self::Bilibili => vec![crate::models::Platform::Bilibili],
            Self::Local => vec![],
            Self::All => {
                // 首选平台在前，其余按固定顺序补齐
                let fixed = [
                    crate::models::Platform::Qq,
                    crate::models::Platform::Netease,
                    crate::models::Platform::Bilibili,
                ];
                let mut order = Vec::with_capacity(3);
                order.push(prefer);
                for p in fixed {
                    if p != prefer && !order.contains(&p) {
                        order.push(p);
                    }
                }
                order
            }
        }
    }

    pub fn includes_local(&self) -> bool {
        matches!(self, Self::Local | Self::All)
    }
}

#[cfg(test)]
mod prefer_order_tests {
    use super::*;
    use crate::models::Platform;

    #[test]
    fn all_prefers_qq_first_by_default_order() {
        let v = PlatformArg::All.as_online_platforms(Platform::Qq);
        assert_eq!(v, vec![Platform::Qq, Platform::Netease, Platform::Bilibili]);
    }

    #[test]
    fn all_can_prefer_netease_first() {
        let v = PlatformArg::All.as_online_platforms(Platform::Netease);
        assert_eq!(v, vec![Platform::Netease, Platform::Qq, Platform::Bilibili]);
    }

    #[test]
    fn all_can_prefer_bilibili_first() {
        let v = PlatformArg::All.as_online_platforms(Platform::Bilibili);
        assert_eq!(v, vec![Platform::Bilibili, Platform::Qq, Platform::Netease]);
    }

    #[test]
    fn explicit_bilibili_only_that_platform() {
        let v = PlatformArg::Bilibili.as_online_platforms(Platform::Qq);
        assert_eq!(v, vec![Platform::Bilibili]);
    }
}

#[derive(Debug, Subcommand)]
pub enum Commands {
    /// 搜索歌曲（网易云 / QQ / B站 / 本地库，默认 all）
    Search {
        /// 搜索关键词
        keyword: String,
        /// 平台：netease | qq | bilibili | local | all
        #[arg(long, value_enum, default_value_t = PlatformArg::All)]
        platform: PlatformArg,
        /// 每个平台返回条数
        #[arg(long, default_value_t = 10)]
        limit: u64,
        /// 第几页（从 1 开始；翻页时 --limit 保持不变）
        #[arg(long, default_value_t = 1, value_parser = clap::value_parser!(u64).range(1..))]
        page: u64,
        /// 输出 JSON：各平台 status=ok|not_logged_in|error 与歌曲 platform/id/title/artists
        #[arg(long)]
        json: bool,
    },
    /// 播放：平台+ID、歌名（搜索首条）、或本地歌单名
    ///
    /// 示例：
    ///   mixly play netease 347230
    ///   mixly play bilibili BV1xx411c7mD
    ///   mixly play bilibili https://www.bilibili.com/video/BV1xx/?p=2
    ///   mixly play "晴天"
    ///   mixly play "晴天" --platform qq --loop
    ///   mixly play "我的歌单"
    ///   mixly play "我的歌单" --random --loop
    ///   mixly play "我的歌单" --playlist
    Play {
        /// 一个参数：歌名或歌单名；两个参数：平台 + 歌曲 ID（如 netease 347230 / bilibili BV1xx:p2）
        #[arg(required = true, num_args = 1..=2)]
        targets: Vec<String>,
        /// 循环：单曲=单曲循环；歌单=列表循环（可与 --random 合用）
        #[arg(long = "loop")]
        r#loop: bool,
        /// 随机播放（主要对歌单：打乱顺序后播放；可与 --loop 合用）
        #[arg(long = "random")]
        random: bool,
        /// 按歌名搜索时的平台（默认 all）；平台+ID 模式可省略
        #[arg(long, value_enum, default_value_t = PlatformArg::All)]
        platform: PlatformArg,
        /// 强制当作本地歌单名（不搜索歌曲）
        #[arg(long)]
        playlist: bool,
        /// B站多分 P 视频：不弹选择，直接按顺序连播全部 P
        #[arg(long)]
        all_parts: bool,
    },
    /// 列出 B 站视频的全部分 P（序号 / 标题 / 时长 / 可播放 id）
    ///
    /// 示例：
    ///   mixly parts BV1xx411c7mD
    ///   mixly parts https://www.bilibili.com/video/BV1xx/
    Parts {
        /// BV 号、av 号或视频 URL
        id: String,
        /// 输出 JSON（每个分 P 的 id 一律带 :pN）
        #[arg(long)]
        json: bool,
    },
    /// 扫码登录指定平台
    Login {
        /// 登录平台：netease | qq | bilibili
        #[arg(long, value_enum)]
        platform: LoginPlatform,
    },
    /// 退出登录并删除本机凭证（仅影响指定平台）
    Logout {
        /// 退出平台：netease | qq | bilibili
        #[arg(long, value_enum)]
        platform: LoginPlatform,
    },
    /// 本地混合歌单管理
    Playlist {
        #[command(subcommand)]
        action: PlaylistCmd,
    },
    /// 本地音乐库（导入文件/目录，可加入混合歌单）
    Local {
        #[command(subcommand)]
        action: LocalCmd,
    },
    /// 启动交互式终端界面（TUI）
    Tui,
    /// 读取当前播放状态（不启动播放器；用于 Claude Code status line）
    Status {
        /// 输出 JSON（机器可读）
        #[arg(long)]
        json: bool,
        /// 输出 Claude Code 音乐状态栏（按 COLUMNS 与 LINES 排布，空间充足时附歌词）
        #[arg(long, conflicts_with = "watch")]
        claude: bool,
        /// 持续输出逐行 JSON（每行一个 NowPlaying 或 null；内容不变不重复输出），供扩展消费
        #[arg(long)]
        watch: bool,
    },
    /// 控制当前播放会话（mixly play、playlist play 或 tui 的队列）
    ///
    /// 示例：
    ///   mixly control pause
    ///   mixly control resume --json
    ///   mixly control next
    Control {
        #[command(subcommand)]
        action: ControlCmd,
        /// 输出一行 JSON 回复（ok/code/error/paused/changed/platform/song_id/title）
        #[arg(long, global = true)]
        json: bool,
    },
    /// 查看 / 修改本地配置（如双平台优先侧）
    Config {
        #[command(subcommand)]
        action: ConfigCmd,
    },
    /// 安装或移除 AI Agent Skill
    Skill {
        #[command(subcommand)]
        action: SkillCmd,
    },
    /// 安装或移除 Claude Code 播放状态栏
    Statusline {
        #[command(subcommand)]
        action: StatusLineCmd,
    },
}

#[derive(Debug, Clone, Copy, Subcommand)]
pub enum ControlCmd {
    /// 暂停（已暂停时重复执行无副作用）
    Pause,
    /// 继续播放（未暂停时重复执行无副作用）
    Resume,
    /// 跳到队列下一首（顺序模式到末尾时报 at_end）
    Next,
}

impl ControlCmd {
    pub fn to_command(self) -> crate::session::ControlCommand {
        match self {
            Self::Pause => crate::session::ControlCommand::Pause,
            Self::Resume => crate::session::ControlCommand::Resume,
            Self::Next => crate::session::ControlCommand::Next,
        }
    }
}

#[derive(Debug, Subcommand)]
pub enum StatusLineCmd {
    /// 配置 Mixly 状态栏；已有状态栏会被保留并组合
    Install {
        /// 覆盖冲突的 Mixly 状态栏配置
        #[arg(long)]
        force: bool,
    },
    /// 移除 Mixly 状态栏并恢复原配置
    Uninstall {
        /// 状态栏后来被修改时仍移除 Mixly 前缀
        #[arg(long)]
        force: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum SkillCmd {
    /// 安装内嵌的 mixly Skill
    #[command(group(
        clap::ArgGroup::new("scope")
            .required(true)
            .multiple(false)
            .args(["global", "project"])
    ))]
    Install {
        #[arg(value_enum)]
        agent: SkillAgent,
        #[arg(long)]
        global: bool,
        #[arg(long)]
        project: bool,
        /// 覆盖内容不同的现有 Skill
        #[arg(long)]
        force: bool,
    },
    /// 卸载 mixly Skill
    #[command(group(
        clap::ArgGroup::new("scope")
            .required(true)
            .multiple(false)
            .args(["global", "project"])
    ))]
    Uninstall {
        #[arg(value_enum)]
        agent: SkillAgent,
        #[arg(long)]
        global: bool,
        #[arg(long)]
        project: bool,
        /// 删除已被修改的 Skill
        #[arg(long)]
        force: bool,
    },
    /// 显示 Skill 的安装路径
    #[command(group(
        clap::ArgGroup::new("scope")
            .required(true)
            .multiple(false)
            .args(["global", "project"])
    ))]
    Path {
        #[arg(value_enum)]
        agent: SkillAgent,
        #[arg(long)]
        global: bool,
        #[arg(long)]
        project: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum LocalCmd {
    /// 导入音频文件或目录到本地库（可顺带加入歌单）
    Import {
        /// 文件或文件夹路径
        path: String,
        /// 导入后加入该本地歌单
        #[arg(long)]
        playlist: Option<String>,
    },
    /// 列出本地库曲目
    List,
    /// 在本地库中按关键词搜索
    Search {
        keyword: String,
        #[arg(long, default_value_t = 20)]
        limit: usize,
    },
    /// 从本地库移除（不删除磁盘文件）
    Remove {
        /// 路径或 id
        id_or_path: String,
    },
}

#[derive(Debug, Subcommand)]
pub enum ConfigCmd {
    /// 打印当前配置要点
    Show,
    /// 设置搜索优先平台：qq | netease | bilibili
    Prefer {
        /// qq、netease 或 bilibili
        platform: String,
    },
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum LoginPlatform {
    Netease,
    Qq,
    Bilibili,
}

#[derive(Debug, Subcommand)]
pub enum PlaylistCmd {
    /// 新建本地歌单
    Create {
        /// 歌单名称
        name: String,
    },
    /// 从网易云 / QQ 音乐的分享链接导入歌单或榜单，另存为本地歌单
    ///
    /// 示例：
    ///   mixly playlist import "https://music.163.com/playlist?id=24381616"
    ///   mixly playlist import "https://y.qq.com/n/ryqq/playlist/7256912512" --name 通勤
    Import {
        /// 分享链接，也可以是包含链接的整段分享文案
        link: String,
        /// 本地歌单名（默认沿用原歌单名）
        #[arg(long)]
        name: Option<String>,
        /// 输出 JSON：id / name / platform / count
        #[arg(long)]
        json: bool,
    },
    /// 列出本地歌单
    List,
    /// 查看歌单内歌曲
    Show {
        /// 歌单 ID 或名称
        id_or_name: String,
        /// 输出 JSON（含下标与歌曲 platform/id/title/artists）
        #[arg(long)]
        json: bool,
    },
    /// 删除歌单
    Delete {
        /// 歌单 ID 或名称
        id_or_name: String,
    },
    /// 重命名歌单
    Rename {
        /// 歌单 ID 或名称
        id_or_name: String,
        /// 新名称
        new_name: String,
    },
    /// 向歌单添加歌曲
    Add {
        /// 歌单 ID 或名称
        id_or_name: String,
        /// 平台：netease | qq | bilibili | local（local 时 song_id 为文件路径）
        platform: String,
        /// 歌曲 ID（B站 为 BV 号/分P；local 平台填绝对/相对路径）
        song_id: String,
        /// 歌曲名（可选）
        #[arg(long)]
        name: Option<String>,
        /// 歌手（可选）
        #[arg(long)]
        artist: Option<String>,
    },
    /// 按序号删除歌单中的歌曲（从 0 开始）
    Remove {
        /// 歌单 ID 或名称
        id_or_name: String,
        /// 歌曲下标（从 0 开始）
        index: usize,
    },
    /// 调整歌单内歌曲顺序（把 from 下标移到 to 下标）
    Move {
        /// 歌单 ID 或名称
        id_or_name: String,
        /// 原下标（从 0 开始）
        from: usize,
        /// 目标下标（从 0 开始）
        to: usize,
    },
    /// 按 mixly 内部队列播放整张歌单
    Play {
        /// 歌单 ID 或名称
        id_or_name: String,
        /// 列表循环
        #[arg(long = "loop")]
        r#loop: bool,
        /// 随机播放（打乱顺序）
        #[arg(long = "random")]
        random: bool,
    },
}
