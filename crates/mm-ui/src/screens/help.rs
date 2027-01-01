//! Help screen: every key binding, grouped and scrollable.

use std::collections::BTreeMap;

use ratatui::Frame;
use ratatui::layout::Rect;

use crate::keymap::Keymap;
use crate::state::AppState;
use crate::widgets::help::{self, Group};

/// Version string shown in the help footer.
const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Keys the list screens handle. They are not rebindable, so they live here
/// next to the screen they belong to rather than in the key map.
const LIST_KEYS: &[(&str, &str)] = &[
    ("j / k", "上下移动"),
    ("g / G", "首行 / 末行"),
    ("Ctrl-d / Ctrl-u", "翻页"),
    ("Enter", "播放 / 打开"),
    ("a / A", "加入队列 / 插播到下一首（含本地搜索结果）"),
    ("d", "删除自建歌单 / 移出已打开歌单或队列中的曲目"),
    ("o", "切换排序"),
    ("z / Z", "提高 / 降低曲目评分（含本地搜索结果）"),
    ("Esc", "返回"),
    ("i / I", "导入 M3U 歌单文件 / 外部歌单链接或文本"),
    ("F6", "DLNA 投放设备选择与控制"),
];

/// Equalizer keys.
const EQ_KEYS: &[(&str, &str)] = &[
    ("1 / 2 / 3", "均衡器 / 音效 / 高级"),
    ("h / l", "选择频段"),
    ("u / d", "增益 ±0.5 dB"),
    ("y / t", "Q ∓0.1"),
    ("p / P", "下一 / 上一预设"),
    ("x / X", "重置频段 / 全部"),
    ("b", "旁路"),
    ("o / s", "分享码导出（s 为旧键）"),
    ("c / v", "抓参考曲线 / 匹配参考"),
    ("i", "导入分享码"),
    (", / .", "选择自定义预设"),
    ("F2 / F5", "保存 / 重命名自定义预设"),
    ("F3 / F4", "应用 / 删除自定义预设"),
];

/// Transport keys that are hard-wired in the player screen.
const PLAYER_KEYS: &[(&str, &str)] = &[
    ("← / →", "快退 / 快进 5 秒（Shift 30 秒）"),
    ("h", "播放页快退 5 秒（l 打开歌词）"),
    ("c", "播放队列（播放页）"),
];

/// Online discovery, FM and modal keys (v0.4.0).
const ONLINE_KEYS: &[(&str, &str)] = &[
    (
        "Tab / Shift-Tab",
        "探索发现七栏：排行榜/我的歌单/推荐/每日/FM/歌手/专辑",
    ),
    ("w", "推荐栏切换 推荐歌单 / 推荐歌曲"),
    (
        "e / h / c / v",
        "在线曲目：入队 / 酷狗红心同步（我喜欢，替代本地收藏）/ 只读评论 / MV",
    ),
    (
        "n / x / Esc",
        "FM：下一首 / 垃圾箱(不喜欢) / 退出 FM 回到原队列（FM 栏内）",
    ),
    ("← / →", "在线搜索：切换 综合/单曲/歌单/专辑/歌手/MV"),
    (
        "评论弹层",
        "j/k 移动 · n/p 翻页 · Tab 热门/最新 · Enter 楼层回复 · c 复制 · Esc 返回/关闭",
    ),
    (
        "MV 弹层",
        "j/k 移动 · Enter 详情 · o 系统外部打开 · c 复制链接 · Esc 返回/关闭",
    ),
    ("r", "刷新当前栏目 / 推荐子列表 / FM 下一首"),
];

/// Navigation and mouse hints.
const UI_KEYS: &[(&str, &str)] = &[
    ("1 - 9 / 0", "主页 … 设置 / 帮助（7-9、0 为浮窗）"),
    ("Tab", "切换分页 / 搜索范围"),
    ("U", "账号浮窗（酷狗概念版登录）"),
    ("F7", "查看最近扫描报告"),
    ("浮窗", "拖标题栏移动 · 点 ✕ 或 Esc 关闭 · 再按快捷键切换"),
    (
        "鼠标",
        "点击选择 · 双击播放 · 拖动浮窗标题栏 / 均衡器 / 进度 / 音量 / 探索发现分屏 · 滚轮滚动 / 音量",
    ),
];

/// The live key bindings as `(action, key label)` pairs.
///
/// Built through [`Keymap`] so the page shows what the terminal actually
/// matches (config overrides included) and cannot drift from the real chords.
pub fn bindings(state: &AppState) -> Vec<(String, String)> {
    let overrides: BTreeMap<String, String> = state.key_bindings.iter().cloned().collect();
    Keymap::from_config(&overrides).pairs()
}

/// Build every help group: the rebindable actions plus the per-screen keys.
pub fn groups(state: &AppState) -> Vec<Group> {
    let mut groups = help::groups_from(&bindings(state));
    for (title, rows) in [
        ("列表", LIST_KEYS),
        ("在线", ONLINE_KEYS),
        ("播放", PLAYER_KEYS),
        ("均衡器", EQ_KEYS),
        ("界面", UI_KEYS),
    ] {
        groups.push(Group {
            title: title.to_string(),
            rows: rows
                .iter()
                .map(|(key, label)| ((*key).to_string(), (*label).to_string()))
                .collect(),
        });
    }
    groups
}

/// Draw the help screen.
pub fn render(frame: &mut Frame, area: Rect, state: &mut AppState) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let theme = state.theme;
    let groups = groups(state);
    let (offset, _) = help::render(frame, area, &groups, &theme, VERSION, state.help_offset);
    // Keep the stored offset inside the page the renderer just laid out.
    state.help_offset = offset;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keymap::DEFAULT_BINDINGS;

    fn rows(state: &AppState) -> Vec<(String, String)> {
        groups(state)
            .into_iter()
            .flat_map(|group| group.rows)
            .collect()
    }

    #[test]
    fn help_covers_every_default_binding_with_the_live_key() {
        let state = AppState::demo();
        let keymap = Keymap::default();
        let rows = rows(&state);
        for (action, _) in DEFAULT_BINDINGS {
            let key = keymap.label(action);
            let label = help::action_label(action);
            assert!(
                rows.iter()
                    .any(|(row_key, row_label)| *row_key == key && *row_label == label),
                "help is missing {action} ({key} → {label})"
            );
        }
    }

    #[test]
    fn help_prints_labels_not_action_ids() {
        let state = AppState::demo();
        let rows = rows(&state);
        for (action, _) in DEFAULT_BINDINGS {
            assert!(
                !rows.iter().any(|(_, label)| label.as_str() == *action),
                "raw action id {action} leaked into the help page"
            );
        }
        assert!(
            rows.iter()
                .any(|(key, label)| key == "Space" && label == "播放 / 暂停"),
            "the space binding should read Space → 播放 / 暂停"
        );
    }

    #[test]
    fn screen_groups_are_all_present() {
        let state = AppState::demo();
        let titles: Vec<String> = groups(&state).into_iter().map(|g| g.title).collect();
        for wanted in [
            "全局（可在 [keys] 中自定义）",
            "列表",
            "在线",
            "播放",
            "均衡器",
            "界面",
        ] {
            assert!(
                titles.iter().any(|title| title.as_str() == wanted),
                "missing {wanted}"
            );
        }
        assert!(
            rows(&state)
                .iter()
                .any(|(_, label)| label.contains("酷狗红心同步")),
            "help must document the separate online heart key"
        );
    }

    #[test]
    fn help_scrolls_with_the_stored_offset() {
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;

        let mut state = AppState::demo();
        state.navigate(crate::state::Screen::Help);
        let backend = TestBackend::new(80, 24);
        let mut terminal = Terminal::new(backend).expect("terminal");
        terminal
            .draw(|frame| render(frame, frame.area(), &mut state))
            .expect("draw");
        assert_eq!(state.help_offset, 0);
        let first_page = terminal.backend().buffer().clone();

        state.help_offset = 20;
        terminal
            .draw(|frame| render(frame, frame.area(), &mut state))
            .expect("draw");
        assert_eq!(state.help_offset, 20, "a valid offset is kept");
        let second_page = terminal.backend().buffer().clone();
        assert_ne!(first_page, second_page, "scrolling changed the page");

        state.help_offset = usize::MAX;
        terminal
            .draw(|frame| render(frame, frame.area(), &mut state))
            .expect("draw");
        assert!(
            state.help_offset < usize::MAX,
            "an oversized offset is clamped in the state"
        );
    }
}
