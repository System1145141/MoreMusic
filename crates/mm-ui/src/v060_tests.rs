//! v0.6.0 feature tests for public UI contracts (M6-01..M6-09).
#![allow(clippy::field_reassign_with_default)]

use mm_core::Playlist;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::crossterm::event::{
    KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};

use crate::action::{
    Action, CastAction, LibraryAction, LoginAction, PlaylistImportAction, SettingsEdit, SettingsKey,
};
use crate::keymap::{Keymap, activate_settings_row, handle_key, handle_paste};
use crate::mouse::{Pane, TabKind, Target, build_hit_map, handle_mouse};
use crate::render;
use crate::state::{
    AccountQrKind, AccountTab, AppState, CastDeviceView, CastUiPhase, DayActivityView, DialogKind,
    HistoryPage, ImportConflictPolicy, ImportItemStatus, ImportPreviewItem, ImportSourceKind,
    ListeningStatsView, PlaylistImportFocus, PlaylistImportModal, PlaylistImportStage, QrStatus,
    SavedAccountSummary, Screen, SettingsSection, SettingsView, StatsRowView, build_section,
    heatmap_level,
};

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn ctrl(ch: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(ch), KeyModifiers::CONTROL)
}

fn draw_frame(state: &mut AppState, width: u16, height: u16) -> String {
    let backend = TestBackend::new(width, height);
    let mut terminal = Terminal::new(backend).expect("terminal");
    terminal.draw(|frame| render(frame, state)).expect("draw");
    let buffer = terminal.backend().buffer();
    let mut text = String::new();
    for y in 0..height {
        for x in 0..width {
            text.push_str(buffer[(x, y)].symbol());
        }
        text.push('\n');
    }
    text.chars().filter(|c| !c.is_whitespace()).collect()
}

fn saved_account(userid: u64, nickname: &str, current: bool) -> SavedAccountSummary {
    SavedAccountSummary {
        userid,
        nickname: Some(nickname.to_string()),
        avatar: None,
        vip_type: 1,
        is_current: current,
        saved_at: 1_700_000_000,
        last_used_at: 1_700_000_100,
    }
}

fn sample_stats() -> ListeningStatsView {
    let row = |key: &str, title: &str, artist: &str| StatsRowView {
        key: key.into(),
        title: title.into(),
        artist: artist.into(),
        album: "专辑".into(),
        played_ms: 300_000,
        plays: 12,
    };
    ListeningStatsView {
        total_ms: 3_900_000,
        total_plays: 42,
        top_tracks_7d: vec![row("t1", "晴天", "周杰伦"), row("t2", "夜曲", "周杰伦")],
        top_tracks_all: vec![row("t1", "晴天", "周杰伦")],
        top_artists_7d: vec![row("a1", "周杰伦", "")],
        top_artists_all: vec![row("a1", "周杰伦", "")],
        top_albums_7d: vec![row("b1", "叶惠美", "周杰伦")],
        top_albums_all: vec![row("b1", "叶惠美", "周杰伦")],
        heatmap_35d: (0..35)
            .map(|i| DayActivityView {
                day: format!("12-{i:02}"),
                played_ms: (i as u64) * 10_000,
            })
            .collect(),
        clock_24h: (0..24).map(|h| (h as u64) * 60_000).collect(),
        loading: false,
        message: None,
    }
}

// ---------------------------------------------------------------------------
// 1. Account tabs, QR kinds, multi-account list, token import & logout dialogs
// ---------------------------------------------------------------------------

#[test]
fn account_tabs_cycle_render_and_hide_foreign_qr() {
    let mut state = AppState::demo();
    state.navigate(Screen::Account);
    state.account.qr = crate::widgets::qr::build_qr("https://kugou-only.example/qr");
    state.account.qr_kind = AccountQrKind::Kugou;
    state.account.qr_status = QrStatus::Waiting;

    // Tab order cycles all six tabs and wraps.
    let mut seen = Vec::new();
    for _ in 0..AccountTab::ALL.len() {
        seen.push(state.account.tab);
        handle_key(&mut state, key(KeyCode::Tab), &Keymap::default());
    }
    assert_eq!(seen, AccountTab::ALL.to_vec());
    assert_eq!(state.account.tab, AccountTab::Qr);

    // On QQ tab with a Kugou QR ticket, the Kugou QR must NOT be drawn.
    state.account.tab = AccountTab::Qq;
    let text = draw_frame(&mut state, 80, 24);
    assert!(text.contains("按r获取QQ登录二维码"), "{text}");
    assert!(!text.contains("kugou-only"), "foreign QR leaked: {text}");
    for tab in AccountTab::ALL {
        assert!(
            text.contains(tab.title()),
            "missing tab title {} in {text}",
            tab.title()
        );
    }

    // Matching QQ ticket renders and uses QQ scan caption; Cancelled supported.
    state.account.qr_kind = AccountQrKind::Qq;
    let text = draw_frame(&mut state, 80, 24);
    assert!(text.contains("请使用QQ扫码"), "{text}");
    state.account.qr_status = QrStatus::Cancelled;
    let text = draw_frame(&mut state, 80, 24);
    assert!(text.contains("已取消扫码，按r重新获取"), "{text}");

    // WeChat tab prompts and cancels via explicit actions.
    state.account.tab = AccountTab::WeChat;
    state.account.qr_kind = AccountQrKind::Kugou;
    let text = draw_frame(&mut state, 80, 24);
    assert!(text.contains("按r获取微信登录二维码"), "{text}");
    let actions = handle_key(&mut state, key(KeyCode::Char('r')), &Keymap::default());
    assert!(matches!(
        actions.as_slice(),
        [Action::Login(LoginAction::StartWxQr)]
    ));
    assert_eq!(state.account.qr_kind, AccountQrKind::WeChat);
    let actions = handle_key(&mut state, key(KeyCode::Char('c')), &Keymap::default());
    assert!(matches!(
        actions.as_slice(),
        [Action::Login(LoginAction::CancelQr)]
    ));
    assert_eq!(state.account.qr_status, QrStatus::Cancelled);

    state.account.tab = AccountTab::Qq;
    let actions = handle_key(&mut state, key(KeyCode::Enter), &Keymap::default());
    assert!(matches!(
        actions.as_slice(),
        [Action::Login(LoginAction::StartQqQr)]
    ));

    // All tabs render without panicking at 80x24 and 160x48, Accounts empty hint too.
    for tab in AccountTab::ALL {
        state.account.tab = tab;
        for (w, h) in [(80u16, 24u16), (160, 48)] {
            let _ = draw_frame(&mut state, w, h);
        }
    }
    assert!(text.contains("微信登录"));
}

#[test]
fn saved_accounts_selection_import_remove_and_logout_branches() {
    let mut state = AppState::demo();
    state.navigate(Screen::Account);
    state.account.tab = AccountTab::Accounts;
    state.account.saved_accounts = vec![
        saved_account(1001, "大号", true),
        saved_account(1002, "小号", false),
    ];
    let keymap = Keymap::default();

    // j/k and arrows move selection clamped to saved_accounts, not 5.
    let text = draw_frame(&mut state, 80, 24);
    assert!(text.contains("已保存2个账号"), "{text}");
    assert!(text.contains("会员"), "{text}");
    handle_key(&mut state, key(KeyCode::Char('j')), &keymap);
    assert_eq!(state.account_selected, 1);
    handle_key(&mut state, key(KeyCode::Char('j')), &keymap);
    assert_eq!(state.account_selected, 1, "clamped to last saved row");
    handle_key(&mut state, key(KeyCode::Down), &keymap);
    assert_eq!(state.account_selected, 1);

    let actions = handle_key(&mut state, key(KeyCode::Enter), &keymap);
    assert!(matches!(
        actions.as_slice(),
        [Action::Login(LoginAction::SwitchAccount(1002))]
    ));

    // i opens token import dialog and Enter confirms with the pasted buffer.
    let actions = handle_key(&mut state, key(KeyCode::Char('i')), &keymap);
    assert!(matches!(actions.as_slice(), [Action::None]));
    assert_eq!(
        state.dialog.as_ref().map(|d| &d.kind),
        Some(&DialogKind::ImportToken)
    );
    for ch in "{\"token\":\"abc\"}".chars() {
        handle_key(&mut state, key(KeyCode::Char(ch)), &keymap);
    }
    let actions = handle_key(&mut state, key(KeyCode::Enter), &keymap);
    assert!(
        matches!(
            actions.as_slice(),
            [Action::Login(LoginAction::ImportToken(text))] if text == "{\"token\":\"abc\"}"
        ),
        "{actions:?}"
    );
    assert!(state.dialog.is_none());

    // d on a saved row asks confirmation to remove THAT account's credentials.
    handle_key(&mut state, key(KeyCode::Char('d')), &keymap);
    assert_eq!(
        state.dialog.as_ref().map(|d| d.kind.clone()),
        Some(DialogKind::RemoveSavedAccount(1002))
    );
    handle_key(&mut state, key(KeyCode::Tab), &keymap);
    let actions = handle_key(&mut state, key(KeyCode::Enter), &keymap);
    assert!(matches!(
        actions.as_slice(),
        [Action::Login(LoginAction::RemoveAccount(1002))]
    ));

    // Token import works from Info tab too, and empty input is rejected cleanly.
    state.account.tab = AccountTab::Info;
    handle_key(&mut state, key(KeyCode::Char('i')), &keymap);
    let actions = handle_key(&mut state, key(KeyCode::Enter), &keymap);
    assert!(
        matches!(actions.as_slice(), [Action::None]),
        "empty input must not import"
    );
    assert!(state.dialog.is_some(), "dialog stays open for empty token");
    handle_key(&mut state, key(KeyCode::Esc), &keymap);

    // SavedAccountSummary fallbacks.
    let fallback = SavedAccountSummary {
        userid: 77,
        nickname: Some("  ".into()),
        vip_type: 0,
        ..Default::default()
    };
    assert_eq!(fallback.display_name(), "账号 77");
    assert_eq!(fallback.vip_label(), "非会员");
}

#[test]
fn mouse_switches_account_tabs_and_double_clicks_saved_rows() {
    let mut state = AppState::demo();
    state.navigate(Screen::Account);
    draw_frame(&mut state, 80, 24);

    let qq_tab = Target::TabStrip {
        kind: TabKind::Account,
        index: 2,
    };
    click_target(&mut state, qq_tab);
    assert_eq!(state.account.tab, AccountTab::Qq);

    let accounts_tab = Target::TabStrip {
        kind: TabKind::Account,
        index: 5,
    };
    click_target(&mut state, accounts_tab);
    assert_eq!(state.account.tab, AccountTab::Accounts);

    state.account.saved_accounts =
        vec![saved_account(11, "A", true), saved_account(22, "B", false)];
    state.account_selected = 0;
    draw_frame(&mut state, 80, 24);
    let row_target = Target::ListRow {
        pane: Pane::AccountSaved,
        index: 1,
    };
    let _ = click_target(&mut state, row_target);
    assert_eq!(state.account_selected, 1);
    let actions = click_target(&mut state, row_target);
    assert!(
        matches!(
            actions.as_slice(),
            [Action::Login(LoginAction::SwitchAccount(22))]
        ),
        "{actions:?}"
    );
}

fn mouse_click(state: &mut AppState, column: u16, row: u16) -> Vec<Action> {
    handle_mouse(
        state,
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column,
            row,
            modifiers: KeyModifiers::NONE,
        },
    )
}

fn click_target(state: &mut AppState, wanted: Target) -> Vec<Action> {
    let rect = build_hit_map(state.viewport, state)
        .into_iter()
        .find(|(_, target)| *target == wanted)
        .map(|(rect, _)| rect)
        .unwrap_or_else(|| panic!("target {wanted:?} missing from hit map"));
    mouse_click(state, rect.x + rect.width / 2, rect.y)
}

// ---------------------------------------------------------------------------
// 2. Listening statistics sub-view on Screen::History
// ---------------------------------------------------------------------------

#[test]
fn heatmap_level_levels_and_edges() {
    assert_eq!(heatmap_level(0, 0), 0);
    assert_eq!(heatmap_level(0, 100), 0);
    assert_eq!(heatmap_level(10, 0), 0);
    assert_eq!(heatmap_level(1, 100), 1);
    assert_eq!(heatmap_level(25, 100), 1);
    assert_eq!(heatmap_level(26, 100), 2);
    assert_eq!(heatmap_level(50, 100), 2);
    assert_eq!(heatmap_level(75, 100), 3);
    assert_eq!(heatmap_level(76, 100), 4);
    assert_eq!(heatmap_level(100, 100), 4);
    assert_eq!(heatmap_level(u64::MAX, u64::MAX), 4);
}

#[test]
fn history_stats_keys_toggle_and_do_not_trigger_global_shortcuts() {
    let mut state = AppState::demo();
    state.navigate(Screen::History);
    state.library.tab = crate::LibraryTab::History;
    let keymap = Keymap::default();

    let actions = handle_key(&mut state, key(KeyCode::Tab), &keymap);
    assert_eq!(state.history_page, HistoryPage::Stats);
    assert!(matches!(
        actions.as_slice(),
        [Action::Library(LibraryAction::LoadListeningStats)]
    ));

    handle_key(&mut state, key(KeyCode::Left), &keymap);
    assert!(state.stats_all_time);
    handle_key(&mut state, key(KeyCode::Right), &keymap);
    assert!(!state.stats_all_time);

    handle_key(&mut state, key(KeyCode::Char('b')), &keymap);
    assert_eq!(state.stats_board, 1);
    handle_key(&mut state, key(KeyCode::Char('b')), &keymap);
    assert_eq!(state.stats_board, 2);
    handle_key(&mut state, key(KeyCode::Char('b')), &keymap);
    assert_eq!(state.stats_board, 0);

    let unsupported_before = state.library.unsupported_only;
    let actions = handle_key(&mut state, key(KeyCode::Char('x')), &keymap);
    assert!(matches!(
        actions.as_slice(),
        [Action::Library(LibraryAction::ExportListeningStats {
            json: false
        })]
    ));
    assert_eq!(state.library.unsupported_only, unsupported_before);

    let actions = handle_key(
        &mut state,
        KeyEvent::new(KeyCode::Char('X'), KeyModifiers::SHIFT),
        &keymap,
    );
    assert!(matches!(
        actions.as_slice(),
        [Action::Library(LibraryAction::ExportListeningStats {
            json: true
        })]
    ));
    let actions = handle_key(&mut state, key(KeyCode::Char('r')), &keymap);
    assert!(matches!(
        actions.as_slice(),
        [Action::Library(LibraryAction::LoadListeningStats)]
    ));

    // Esc returns to Recent; Tab/BackTab roundtrip.
    handle_key(&mut state, key(KeyCode::Esc), &keymap);
    assert_eq!(state.history_page, HistoryPage::Recent);
    handle_key(&mut state, key(KeyCode::BackTab), &keymap);
    assert_eq!(state.history_page, HistoryPage::Stats);

    // q opens quit confirmation as normal global shortcut; digits switch screens.
    handle_key(&mut state, key(KeyCode::Char('q')), &keymap);
    assert_eq!(
        state.dialog.as_ref().map(|d| &d.kind),
        Some(&DialogKind::Quit)
    );
    handle_key(&mut state, key(KeyCode::Esc), &keymap);
    state.history_page = HistoryPage::Stats;
    handle_key(&mut state, key(KeyCode::Char('1')), &keymap);
    assert_eq!(state.screen, Screen::Home);
}

#[test]
fn history_stats_dashboard_renders_sample_and_loading_states() {
    let mut state = AppState::demo();
    state.navigate(Screen::History);
    state.library.tab = crate::LibraryTab::History;
    state.history_page = HistoryPage::Stats;
    state.listening_stats = sample_stats();

    for (w, h) in [(80u16, 24u16), (160, 48)] {
        let text = draw_frame(&mut state, w, h);
        assert!(
            text.contains("总实听1h5m·有效播放42次"),
            "summary missing at {w}x{h}: {text}"
        );
        assert!(text.contains("常听曲目·近7天"), "{text}");
        assert!(text.contains("晴天"), "{text}");
        assert!(text.contains("近35天活跃"), "{text}");
        assert!(text.contains("24小时音乐时钟"), "{text}");
    }
    state.stats_board = 1;
    assert!(draw_frame(&mut state, 80, 24).contains("常听歌手"));
    state.stats_board = 2;
    assert!(draw_frame(&mut state, 80, 24).contains("常听专辑"));
    state.stats_all_time = true;
    assert!(draw_frame(&mut state, 80, 24).contains("全部时间"));

    // Loading + empty state never panics and shows loading indicator.
    state.listening_stats = ListeningStatsView {
        loading: true,
        message: Some("正在统计…".into()),
        ..Default::default()
    };
    let text = draw_frame(&mut state, 80, 24);
    assert!(text.contains("加载中"), "{text}");
    assert!(text.contains("正在统计"), "{text}");

    // Recent page keeps rendering the classic history table and sub-tab strip.
    state.history_page = HistoryPage::Recent;
    let text = draw_frame(&mut state, 80, 24);
    assert!(
        text.contains("最近播放") && text.contains("听歌统计"),
        "{text}"
    );
}

#[test]
fn mouse_clicks_history_subtabs_and_never_plays_on_stats() {
    let mut state = AppState::demo();
    state.navigate(Screen::History);
    state.library.tab = crate::LibraryTab::History;
    state.history_page = HistoryPage::Recent;
    draw_frame(&mut state, 80, 24);

    let stats_tab = Target::TabStrip {
        kind: TabKind::HistoryPage,
        index: 1,
    };
    let actions = click_target(&mut state, stats_tab);
    assert_eq!(state.history_page, HistoryPage::Stats);
    assert!(matches!(
        actions.as_slice(),
        [Action::Library(LibraryAction::LoadListeningStats)]
    ));
    draw_frame(&mut state, 80, 24);
    let has_history_rows = build_hit_map(state.viewport, &state).iter().any(|(_, t)| {
        matches!(
            t,
            Target::ListRow {
                pane: Pane::History,
                ..
            }
        )
    });
    assert!(
        !has_history_rows,
        "Stats page must not register history track rows"
    );

    let recent_tab = Target::TabStrip {
        kind: TabKind::HistoryPage,
        index: 0,
    };
    let actions = click_target(&mut state, recent_tab);
    assert_eq!(state.history_page, HistoryPage::Recent);
    assert!(matches!(actions.as_slice(), [Action::None]));
}

// ---------------------------------------------------------------------------
// 3. External playlist import modal
// ---------------------------------------------------------------------------

fn modal_with_items() -> PlaylistImportModal {
    let mut modal = PlaylistImportModal {
        task_id: 42,
        stage: PlaylistImportStage::Preview,
        ..Default::default()
    };
    modal.items = vec![
        ImportPreviewItem {
            title: "晴天".into(),
            artist: "周杰伦".into(),
            matched_title: Some("晴天".into()),
            matched_artist: Some("周杰伦".into()),
            status: ImportItemStatus::Matched,
        },
        ImportPreviewItem {
            title: "失落之歌".into(),
            artist: "某某".into(),
            matched_title: None,
            matched_artist: None,
            status: ImportItemStatus::Unmatched("无匹配".into()),
        },
        ImportPreviewItem {
            title: "夜曲".into(),
            artist: "周杰伦".into(),
            matched_title: Some("夜曲".into()),
            matched_artist: Some("周杰伦".into()),
            status: ImportItemStatus::Matched,
        },
    ];
    modal.matched_count = 2;
    modal.unmatched_count = 1;
    modal.total = 3;
    modal
}

#[test]
fn playlist_import_input_typing_and_start_and_cancel() {
    let mut state = AppState::demo();
    state.library.playlists = vec![
        Playlist {
            id: 7,
            name: "跑步歌单".into(),
            ..Default::default()
        },
        Playlist {
            id: 8,
            name: "通勤".into(),
            ..Default::default()
        },
    ];
    state.playlist_import = Some(PlaylistImportModal::default());
    let keymap = Keymap::default();

    // Focus the input area via Tab from default SourceKind focus.
    handle_key(&mut state, key(KeyCode::Tab), &keymap);
    assert_eq!(
        state.playlist_import.as_ref().map(|m| m.focus),
        Some(PlaylistImportFocus::Input)
    );

    let url = "https://music.163.com/playlist?id=99&x=q+s";
    for ch in url.chars() {
        handle_key(&mut state, key(KeyCode::Char(ch)), &keymap);
    }
    let modal = state.playlist_import.as_ref().expect("modal still open");
    assert_eq!(
        modal.input, url,
        "q/+ letters must type, never trigger globals"
    );
    assert!(state.dialog.is_none(), "typing must not open quit dialog");

    // Paste inserts text cleanly (including newlines).
    handle_paste(&mut state, "\n第二行-歌手");
    assert!(
        state
            .playlist_import
            .as_ref()
            .unwrap()
            .input
            .ends_with("\n第二行-歌手")
    );
    // Ctrl+U clears the buffer.
    handle_key(&mut state, ctrl('u'), &keymap);
    assert!(state.playlist_import.as_ref().unwrap().input.is_empty());

    // Ctrl+S starts from anywhere in Input stage.
    handle_key(&mut state, key(KeyCode::Char('q')), &keymap);
    let actions = handle_key(&mut state, ctrl('s'), &keymap);
    assert!(
        matches!(
            actions.as_slice(),
            [Action::PlaylistImport(PlaylistImportAction::Start { source_kind: ImportSourceKind::Url, text })] if text == "q"
        ),
        "{actions:?}"
    );
    assert_eq!(
        state.playlist_import.as_ref().map(|m| m.stage),
        Some(PlaylistImportStage::Working)
    );

    // Working stage: Esc emits Cancel{task_id} and closes the modal.
    state.playlist_import.as_mut().unwrap().task_id = 1234;
    let actions = handle_key(&mut state, key(KeyCode::Esc), &keymap);
    assert!(matches!(
        actions.as_slice(),
        [Action::PlaylistImport(PlaylistImportAction::Cancel {
            task_id: 1234
        })]
    ));
    assert!(state.playlist_import.is_none());

    // Source kind / target / conflict policy / name editing via focus cycle.
    state.playlist_import = Some(PlaylistImportModal::default());
    handle_key(&mut state, key(KeyCode::Right), &keymap); // SourceKind -> Text
    assert_eq!(
        state.playlist_import.as_ref().map(|m| m.source_kind),
        Some(ImportSourceKind::Text)
    );
    // Text mode: Enter inserts a newline instead of starting.
    handle_key(&mut state, key(KeyCode::Tab), &keymap); // -> Input
    handle_key(&mut state, key(KeyCode::Char('歌')), &keymap);
    handle_key(&mut state, key(KeyCode::Enter), &keymap);
    assert_eq!(state.playlist_import.as_ref().unwrap().input, "歌\n");

    // Tab -> Target, Right -> first existing playlist (sets name cache too).
    handle_key(&mut state, key(KeyCode::Tab), &keymap); // -> Target
    handle_key(&mut state, key(KeyCode::Right), &keymap);
    let modal = state.playlist_import.as_ref().unwrap();
    assert_eq!(modal.target_existing_id, Some(7));
    assert_eq!(modal.target_existing_name.as_deref(), Some("跑步歌单"));

    // Tab from Target (when existing) skips name/policy and lands on Button.
    handle_key(&mut state, key(KeyCode::Tab), &keymap);
    assert_eq!(
        state.playlist_import.as_ref().map(|m| m.focus),
        Some(PlaylistImportFocus::Button)
    );
}

#[test]
fn playlist_import_preview_filter_confirm_and_dialog_stacking() {
    let mut state = AppState::demo();
    state.library.playlists = vec![Playlist {
        id: 7,
        name: "跑步歌单".into(),
        ..Default::default()
    }];
    state.playlist_import = Some(modal_with_items());
    let keymap = Keymap::default();

    handle_key(&mut state, key(KeyCode::Char('j')), &keymap);
    assert_eq!(state.playlist_import.as_ref().unwrap().selected, 1);
    handle_key(&mut state, key(KeyCode::Char('f')), &keymap);
    let modal = state.playlist_import.as_ref().unwrap();
    assert!(modal.show_unmatched_only);
    assert_eq!(modal.visible_indices(), vec![1]);
    assert_eq!(modal.selected, 0, "selection clamped into filtered list");

    // Choose existing target and confirm via Button focus.
    state
        .playlist_import
        .as_mut()
        .unwrap()
        .set_focus(PlaylistImportFocus::Target);
    handle_key(&mut state, key(KeyCode::Right), &keymap);
    state
        .playlist_import
        .as_mut()
        .unwrap()
        .set_focus(PlaylistImportFocus::Button);
    let actions = handle_key(&mut state, key(KeyCode::Enter), &keymap);
    assert!(
        matches!(
            actions.as_slice(),
            [Action::PlaylistImport(PlaylistImportAction::Confirm {
                task_id: 42,
                target_existing_id: Some(7),
                conflict_policy: ImportConflictPolicy::RenameNew,
                ..
            })]
        ),
        "{actions:?}"
    );
    assert_eq!(
        state.playlist_import.as_ref().map(|m| m.stage),
        Some(PlaylistImportStage::Committing)
    );

    // A DialogState stacked on top of the import modal receives keys first.
    state.open_dialog(crate::DialogState::info("提示", "正在处理"));
    let before = state.playlist_import.as_ref().map(|m| m.stage);
    let _ = handle_key(&mut state, key(KeyCode::Enter), &keymap);
    assert!(state.dialog.is_none(), "top dialog closed by Enter");
    assert_eq!(
        state.playlist_import.as_ref().map(|m| m.stage),
        before,
        "modal untouched"
    );

    // Esc in Preview closes via PlaylistImportAction::Close.
    state.playlist_import.as_mut().unwrap().stage = PlaylistImportStage::Preview;
    let actions = handle_key(&mut state, key(KeyCode::Esc), &keymap);
    assert!(matches!(
        actions.as_slice(),
        [Action::PlaylistImport(PlaylistImportAction::Close)]
    ));
    assert!(state.playlist_import.is_none());

    // Done stage closes on Enter.
    let mut done = modal_with_items();
    done.stage = PlaylistImportStage::Done;
    state.playlist_import = Some(done);
    let actions = handle_key(&mut state, key(KeyCode::Enter), &keymap);
    assert!(matches!(
        actions.as_slice(),
        [Action::PlaylistImport(PlaylistImportAction::Close)]
    ));
    assert!(state.playlist_import.is_none());
}

#[test]
fn playlist_import_renders_and_clicks_buttons_and_close() {
    let mut state = AppState::demo();

    // Input stage via full render + mouse close button.
    let mut input_modal = PlaylistImportModal::default();
    input_modal.input = "https://example.com/list".into();
    state.playlist_import = Some(input_modal);
    let text = draw_frame(&mut state, 80, 24);
    assert!(text.contains("外部歌单导入"), "{text}");

    let actions = click_target(&mut state, Target::PlaylistImportClose);
    assert!(matches!(
        actions.as_slice(),
        [Action::PlaylistImport(PlaylistImportAction::Close)]
    ));
    assert!(state.playlist_import.is_none());

    // Click start button emits Start.
    state.playlist_import = Some(PlaylistImportModal {
        input: "http://music.163.com/x".into(),
        ..Default::default()
    });
    draw_frame(&mut state, 80, 24);
    let actions = click_target(&mut state, Target::PlaylistImportButton(1));
    assert!(matches!(
        actions.as_slice(),
        [Action::PlaylistImport(PlaylistImportAction::Start { .. })]
    ));

    // Outside click (top-left corner) closes the modal and emits Close.
    draw_frame(&mut state, 80, 24);
    let actions = mouse_click(&mut state, 0, 0);
    assert!(matches!(
        actions.as_slice(),
        [Action::PlaylistImport(PlaylistImportAction::Close)]
    ));
    assert!(state.playlist_import.is_none());

    // Working cancel button + preview row click select via mouse.
    state.playlist_import = Some(PlaylistImportModal {
        stage: PlaylistImportStage::Working,
        task_id: 55,
        ..Default::default()
    });
    draw_frame(&mut state, 80, 24);
    let actions = click_target(&mut state, Target::PlaylistImportButton(0));
    assert!(matches!(
        actions.as_slice(),
        [Action::PlaylistImport(PlaylistImportAction::Cancel {
            task_id: 55
        })]
    ));

    state.playlist_import = Some(modal_with_items());
    draw_frame(&mut state, 80, 24);
    click_target(&mut state, Target::PlaylistImportRow(2));
    assert_eq!(state.playlist_import.as_ref().unwrap().selected, 2);
}

// ---------------------------------------------------------------------------
// 4. Cast picker modal, F6 shortcut and status bar indicator
// ---------------------------------------------------------------------------

fn cast_devices() -> Vec<CastDeviceView> {
    vec![
        CastDeviceView {
            id: "dev-1".into(),
            name: "客厅音箱".into(),
            model: "M1".into(),
            location: "http://10.0.0.2".into(),
        },
        CastDeviceView {
            id: "dev-2".into(),
            name: "书房电视".into(),
            model: "TV2".into(),
            location: "http://10.0.0.3".into(),
        },
    ]
}

#[test]
fn cast_picker_keyboard_shortcuts_and_rendering() {
    let mut state = AppState::demo();
    let keymap = Keymap::default();

    let actions = handle_key(&mut state, key(KeyCode::F(6)), &keymap);
    assert!(matches!(
        actions.as_slice(),
        [Action::Cast(CastAction::OpenPicker)]
    ));
    assert!(state.cast.picker_open && state.cast.scanning);
    assert!(draw_frame(&mut state, 80, 24).contains("正在搜索局域网投放设备"));

    // `q` must NOT open quit dialog while picker is open.
    let actions = handle_key(&mut state, key(KeyCode::Char('q')), &keymap);
    assert!(matches!(actions.as_slice(), [Action::None]));
    assert!(state.dialog.is_none());

    state.cast.scanning = false;
    state.cast.phase = CastUiPhase::Disconnected;
    assert!(draw_frame(&mut state, 80, 24).contains("未发现在线投放设备"));

    state.cast.devices = cast_devices();
    state.cast.scanning = false;
    state.cast.phase = CastUiPhase::Disconnected;
    let text = draw_frame(&mut state, 80, 24);
    assert!(
        text.contains("客厅音箱") && text.contains("书房电视"),
        "{text}"
    );
    assert!(text.contains("已断开投放"), "{text}");

    handle_key(&mut state, key(KeyCode::Char('j')), &keymap);
    assert_eq!(state.cast.selected, 1);
    let actions = handle_key(&mut state, key(KeyCode::Char('+')), &keymap);
    assert!(matches!(
        actions.as_slice(),
        [Action::Cast(CastAction::SetVolume(55))]
    ));
    assert_eq!(state.cast.volume, 55);
    let actions = handle_key(&mut state, key(KeyCode::Char('-')), &keymap);
    assert!(matches!(
        actions.as_slice(),
        [Action::Cast(CastAction::SetVolume(50))]
    ));
    let actions = handle_key(&mut state, key(KeyCode::Char('r')), &keymap);
    assert!(matches!(
        actions.as_slice(),
        [Action::Cast(CastAction::RefreshDevices)]
    ));
    assert!(state.cast.scanning);

    let actions = handle_key(&mut state, key(KeyCode::Enter), &keymap);
    assert!(matches!(
        actions.as_slice(),
        [Action::Cast(CastAction::Connect(id))] if id == "dev-2"
    ));
    assert!(!state.cast.picker_open, "Connect closes picker immediately");
    assert_eq!(state.cast.message.as_deref(), Some("正在连接…"));

    // Status bar indicator appears for active cast phases.
    state.cast.phase = CastUiPhase::Playing;
    state.cast.device_name = Some("书房电视".into());
    let bar_text = crate::widgets::status_bar::cast_status_label(&state);
    assert!(
        bar_text
            .as_deref()
            .is_some_and(|s| s.contains("投放") && s.contains("书房电视"))
    );
    let painted = draw_frame(&mut state, 120, 30);
    assert!(
        painted.contains("投放"),
        "cast indicator drawn in bar: {painted}"
    );

    // F6 toggles close; Esc also closes with ClosePicker.
    let actions = handle_key(&mut state, key(KeyCode::F(6)), &keymap);
    assert!(matches!(
        actions.as_slice(),
        [Action::Cast(CastAction::OpenPicker)]
    ));
    let actions = handle_key(&mut state, key(KeyCode::F(6)), &keymap);
    assert!(matches!(
        actions.as_slice(),
        [Action::Cast(CastAction::ClosePicker)]
    ));
    assert!(!state.cast.picker_open);

    // Settings action rows for castScan / castDisconnect / checkUpdate.
    state.settings.section = SettingsSection::Audio;
    state.refresh_settings_rows();
    state.settings.row = state
        .settings
        .items
        .iter()
        .position(|i| i.key == SettingsKey::Key("action.castScan".into()))
        .expect("castScan row");
    let actions = activate_settings_row(&mut state);
    assert!(matches!(
        actions.as_slice(),
        [Action::Cast(CastAction::OpenPicker)]
    ));
    assert!(state.cast.picker_open);
    state.cast.picker_open = false;

    state.settings.row = state
        .settings
        .items
        .iter()
        .position(|i| i.key == SettingsKey::Key("action.castDisconnect".into()))
        .expect("castDisconnect row");
    let actions = activate_settings_row(&mut state);
    assert!(matches!(
        actions.as_slice(),
        [Action::Cast(CastAction::Disconnect)]
    ));

    state.settings.section = SettingsSection::About;
    state.refresh_settings_rows();
    state.settings.row = state
        .settings
        .items
        .iter()
        .position(|i| i.key == SettingsKey::Key("action.checkUpdate".into()))
        .expect("checkUpdate row");
    let actions = activate_settings_row(&mut state);
    assert!(matches!(actions.as_slice(), [Action::CheckUpdate]));
}

#[test]
fn cast_picker_mouse_select_connect_and_close() {
    let mut state = AppState::demo();
    state.cast.picker_open = true;
    state.cast.devices = cast_devices();
    draw_frame(&mut state, 80, 24);

    click_target(&mut state, Target::CastDeviceRow(1));
    assert_eq!(state.cast.selected, 1);
    draw_frame(&mut state, 80, 24);
    let actions = click_target(&mut state, Target::CastDeviceRow(1));
    assert!(matches!(
        actions.as_slice(),
        [Action::Cast(CastAction::Connect(id))] if id == "dev-2"
    ));

    state.cast.picker_open = true;
    draw_frame(&mut state, 80, 24);
    let actions = click_target(&mut state, Target::CastClose);
    assert!(matches!(
        actions.as_slice(),
        [Action::Cast(CastAction::ClosePicker)]
    ));
    assert!(!state.cast.picker_open);

    state.cast.picker_open = true;
    draw_frame(&mut state, 80, 24);
    let actions = mouse_click(&mut state, 0, 0);
    assert!(matches!(
        actions.as_slice(),
        [Action::Cast(CastAction::ClosePicker)]
    ));
    assert!(!state.cast.picker_open);
}

// ---------------------------------------------------------------------------
// 5. Settings rows, SettingsKey strings, cycling and reset_section
// ---------------------------------------------------------------------------

#[test]
fn new_settings_rows_and_values_round_trip() {
    let mut config = mm_core::Config::default();
    assert_eq!(SettingsKey::SmtcEnabled.as_str(), "integration.smtc");
    assert_eq!(SettingsKey::MprisEnabled.as_str(), "integration.mpris");
    assert_eq!(
        SettingsKey::UpdateCheckOnStart.as_str(),
        "integration.updateCheckOnStart"
    );
    assert_eq!(SettingsKey::CastMuteLocal.as_str(), "cast.muteLocal");
    assert_eq!(
        SettingsKey::CastRememberDevice.as_str(),
        "cast.rememberDevice"
    );
    assert_eq!(
        SettingsKey::CastDefaultVolume.as_str(),
        "cast.defaultVolume"
    );
    assert_eq!(
        SettingsKey::CastDiscoverTimeout.as_str(),
        "cast.discoverTimeoutSecs"
    );

    let audio = build_section(SettingsSection::Audio, &config, &config.keys);
    for key in [
        SettingsKey::SmtcEnabled,
        SettingsKey::MprisEnabled,
        SettingsKey::CastMuteLocal,
        SettingsKey::CastRememberDevice,
        SettingsKey::CastDefaultVolume,
        SettingsKey::CastDiscoverTimeout,
    ] {
        assert!(audio.iter().any(|item| item.key == key), "missing {key:?}");
    }
    assert!(audio.iter().any(
        |item| matches!(item.kind, crate::state::SettingKind::Number { .. })
            && item.key == SettingsKey::CastDefaultVolume
    ));

    let mut view = SettingsView {
        section: SettingsSection::Audio,
        ..Default::default()
    };
    view.rebuild(&config, &config.keys);
    view.row = view
        .items
        .iter()
        .position(|i| i.key == SettingsKey::SmtcEnabled)
        .unwrap();
    assert_eq!(
        view.cycle_value(1),
        Some(SettingsEdit::Set(SettingsKey::SmtcEnabled, "false".into()))
    );
    view.row = view
        .items
        .iter()
        .position(|i| i.key == SettingsKey::CastDefaultVolume)
        .unwrap();
    assert_eq!(
        view.cycle_value(1),
        Some(SettingsEdit::Set(
            SettingsKey::CastDefaultVolume,
            "55".into()
        ))
    );
    view.row = view
        .items
        .iter()
        .position(|i| i.key == SettingsKey::CastDiscoverTimeout)
        .unwrap();
    assert_eq!(
        view.cycle_value(1),
        Some(SettingsEdit::Set(
            SettingsKey::CastDiscoverTimeout,
            "4".into()
        ))
    );

    let about = build_section(SettingsSection::About, &config, &config.keys);
    assert!(
        about
            .iter()
            .any(|i| i.key == SettingsKey::UpdateCheckOnStart)
    );
    assert!(
        about
            .iter()
            .any(|i| i.key == SettingsKey::Key("action.checkUpdate".into())
                && matches!(i.kind, crate::state::SettingKind::Action))
    );

    // reset_section restores the new Audio and About settings defaults.
    config.integration.smtc = false;
    config.integration.mpris = false;
    config.integration.update_check_on_start = true;
    config.cast.mute_local = false;
    config.cast.remember_device = false;
    config.cast.default_volume = 99;
    config.cast.discover_timeout_secs = 12;
    AppState::reset_section(&mut config, SettingsSection::Audio);
    assert!(config.integration.smtc && config.integration.mpris);
    assert!(config.cast.mute_local && config.cast.remember_device);
    assert_eq!(config.cast.default_volume, 50);
    assert_eq!(config.cast.discover_timeout_secs, 3);
    assert!(
        config.integration.update_check_on_start,
        "About reset must not run in Audio reset"
    );
    AppState::reset_section(&mut config, SettingsSection::About);
    assert!(!config.integration.update_check_on_start);

    // DialogConfirm variants map cleanly into Action vectors.
    assert!(matches!(
        crate::DialogConfirm::ImportToken("x".into()).actions().as_slice(),
        [Action::Login(LoginAction::ImportToken(t))] if t == "x"
    ));
    assert!(matches!(
        crate::DialogConfirm::LogoutKeep.actions().as_slice(),
        [Action::Login(LoginAction::LogoutKeep)]
    ));
    assert!(matches!(
        crate::DialogConfirm::RemoveAccount(5).actions().as_slice(),
        [Action::Login(LoginAction::RemoveAccount(5))]
    ));
}

#[test]
fn shift_i_opens_external_playlist_import_modal_from_library() {
    let mut state = AppState::default();
    state.navigate(Screen::Playlists);
    let actions = handle_key(
        &mut state,
        KeyEvent::new(KeyCode::Char('I'), KeyModifiers::SHIFT),
        &Keymap::default(),
    );
    assert!(state.playlist_import.is_some());
    assert!(matches!(
        actions.as_slice(),
        [Action::Library(LibraryAction::LoadPlaylists)]
    ));
}
