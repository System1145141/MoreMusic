//! Help screen: every key binding, grouped and readable at a glance.

use ratatui::Frame;
use ratatui::layout::Rect;

use crate::state::AppState;
use crate::widgets::help::{self, Group};

/// Version string shown in the help footer.
const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Build every help group: configured bindings plus the per-screen keys.
pub fn groups(bindings: &[(String, String)]) -> Vec<Group> {
    let mut groups = help::groups_from(bindings);
    groups.push(Group {
        title: "列表".to_string(),
        rows: vec![
            ("j / k".to_string(), "上下移动".to_string()),
            ("g / G".to_string(), "首行 / 末行".to_string()),
            ("Ctrl-d / Ctrl-u".to_string(), "翻页".to_string()),
            ("Enter".to_string(), "播放 / 打开".to_string()),
            ("a / A".to_string(), "加入队列 / 下一首".to_string()),
            ("d".to_string(), "移除".to_string()),
            ("o".to_string(), "切换排序".to_string()),
            ("z".to_string(), "评分".to_string()),
            ("Esc".to_string(), "返回".to_string()),
        ],
    });
    groups.push(Group {
        title: "均衡器".to_string(),
        rows: vec![
            ("1 / 2 / 3".to_string(), "均衡器 / 音效 / 高级".to_string()),
            ("h / l".to_string(), "选择频段".to_string()),
            ("u / d".to_string(), "增益 ±0.5 dB".to_string()),
            ("y / t".to_string(), "Q ∓0.1".to_string()),
            ("p / P".to_string(), "下一 / 上一预设".to_string()),
            ("x / X".to_string(), "重置频段 / 全部".to_string()),
            ("b".to_string(), "旁路".to_string()),
            ("o / s".to_string(), "分享码导出（s 为旧键）".to_string()),
            ("c / v".to_string(), "抓参考曲线 / 匹配参考".to_string()),
            ("i".to_string(), "导入分享码".to_string()),
            (", / .".to_string(), "选择自定义预设".to_string()),
            ("F2 / F5".to_string(), "保存 / 重命名自定义预设".to_string()),
            ("F3 / F4".to_string(), "应用 / 删除自定义预设".to_string()),
        ],
    });
    groups.push(Group {
        title: "播放".to_string(),
        rows: vec![
            ("空格".to_string(), "播放 / 暂停".to_string()),
            ("[ / ]".to_string(), "上一首 / 下一首".to_string()),
            ("+ / -".to_string(), "音量".to_string()),
            ("m".to_string(), "静音".to_string()),
            ("s / r".to_string(), "随机 / 循环".to_string()),
            ("←/→".to_string(), "快退 / 快进".to_string()),
            ("h".to_string(), "播放页快退 5 秒（l 打开歌词）".to_string()),
            (
                "设置 · 播放".to_string(),
                "睡眠定时 / 队列结束即停".to_string(),
            ),
        ],
    });
    groups.push(Group {
        title: "界面".to_string(),
        rows: vec![
            ("1 - 9 / 0".to_string(), "主页 … 设置 / 帮助".to_string()),
            ("t".to_string(), "切换主题".to_string()),
            ("?".to_string(), "帮助".to_string()),
            ("U".to_string(), "账号（酷狗概念版登录）".to_string()),
            ("Tab".to_string(), "切换分页 / 搜索范围".to_string()),
            (
                "鼠标".to_string(),
                "点击选择 · 双击播放 · 拖动均衡器 / 进度 · 滚轮滚动".to_string(),
            ),
        ],
    });
    groups
}

/// Bindings for the help view: defaults plus any config overrides.
pub fn bindings(state: &AppState) -> Vec<(String, String)> {
    let mut bindings: Vec<(String, String)> = crate::keymap::DEFAULT_BINDINGS
        .iter()
        .map(|(action, key)| (action.to_string(), key.to_string()))
        .collect();
    bindings.extend(state.key_bindings.iter().cloned());
    bindings
}

/// Draw the help screen.
pub fn render(frame: &mut Frame, area: Rect, state: &mut AppState) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let theme = state.theme;
    let groups = groups(&bindings(state));
    help::render(frame, area, &groups, &theme, VERSION);
}
