//! 设置浮层里的可改项。改动立即生效，并写回 settings.json。

use anyhow::Result;

use super::app::{App, TuiDeps};
use crate::config::{load_config, save_config, AppPaths, Config};
use crate::models::Platform;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingItem {
    Prefer,
    Normalize,
    Translation,
}

impl SettingItem {
    pub const ALL: [Self; 3] = [Self::Prefer, Self::Normalize, Self::Translation];

    pub fn label(self) -> &'static str {
        match self {
            Self::Prefer => "优先平台",
            Self::Normalize => "响度均衡",
            Self::Translation => "歌词翻译",
        }
    }

    pub fn hint(self) -> &'static str {
        match self {
            Self::Prefer => "qq → netease → bilibili",
            Self::Normalize => "拉平不同平台、专辑的音量",
            Self::Translation => "当前行下面显示，也可按 t",
        }
    }

    pub fn value(self, app: &App) -> &'static str {
        let on_off = |on| if on { "开" } else { "关" };
        match self {
            Self::Prefer => app.prefer.label_zh(),
            Self::Normalize => on_off(app.normalize),
            Self::Translation => on_off(app.show_translation),
        }
    }
}

/// Enter：切换当前选中的设置项。
pub(super) async fn change_selected(app: &mut App, deps: &TuiDeps) {
    match SettingItem::ALL[app.settings_cursor.min(SettingItem::ALL.len() - 1)] {
        SettingItem::Prefer => cycle_prefer(app),
        SettingItem::Normalize => toggle_normalize(app, deps).await,
        SettingItem::Translation => toggle_translation(app),
    }
}

fn cycle_prefer(app: &mut App) {
    let (next, key) = match app.prefer {
        Platform::Qq => (Platform::Netease, "netease"),
        Platform::Netease => (Platform::Bilibili, "bilibili"),
        // Local 不是合法的优先平台（配置层面只允许三选一），按 QQ 处理
        Platform::Bilibili | Platform::Local => (Platform::Qq, "qq"),
    };
    if persist(app, |cfg| cfg.general.preferred_platform = key.into()) {
        app.prefer = next;
        app.status_message = format!("搜索优先已切换为「{}」并写入配置", next.label_zh());
    }
}

async fn toggle_normalize(app: &mut App, deps: &TuiDeps) {
    let on = !app.normalize;
    if let Err(e) = deps.player.lock().await.set_normalize(on).await {
        app.error = Some(format!("响度均衡切换失败: {e:#}"));
        return;
    }
    app.normalize = on;
    if persist(app, |cfg| cfg.player.normalize = on) {
        app.status_message = format!("响度均衡：{}", if on { "开" } else { "关" });
    }
}

pub(super) fn toggle_translation(app: &mut App) {
    let on = !app.show_translation;
    app.show_translation = on;
    if persist(app, |cfg| cfg.ui.lyric_translation = on) {
        app.status_message = format!("歌词翻译：{}", if on { "开" } else { "关" });
    }
}

/// 读出现有配置、改一项、写回；失败时把原因放进 `app.error`。
fn persist(app: &mut App, change: impl FnOnce(&mut Config)) -> bool {
    let write = || -> Result<()> {
        let paths = AppPaths::discover()?;
        let mut cfg = load_config(&paths.config_file)?;
        change(&mut cfg);
        save_config(&paths.config_file, &cfg)
    };
    match write() {
        Ok(()) => true,
        Err(e) => {
            app.error = Some(format!("写入配置失败: {e:#}"));
            false
        }
    }
}
