//! Every shell command is a gpui action, so keyboard shortcuts, the menu bar
//! and the command palette all dispatch the same thing.

use gpui::{App, KeyBinding, actions};

actions!(
    rigel,
    [
        Quit,
        OpenFolder,
        NewProject,
        NewCollection,
        NewRequest,
        NewFolder,
        CloseTab,
        Send,
        CancelRequest,
        Save,
        SaveAll,
        SaveAs,
        FocusUrl,
        FocusFilter,
        ToggleSidebar,
        ToggleSplit,
        NextTab,
        PrevTab,
        NextCollection,
        PrevCollection,
        PinTab,
        ZoomIn,
        ZoomOut,
        ZoomReset,
        UiZoomIn,
        UiZoomOut,
        OpenPalette,
        FindInResponse,
        CopyResponse,
        SaveResponse,
        Escape,
        ShowWelcome,
        NextPanel,
        ImportCurlFromClipboard,
        ToggleRunner,
        ToggleRuns,
        ToggleLoad,
        ToggleHistory,
        ToggleConsole,
        ToggleImport,
        ToggleExport,
        ToggleCodegen,
        ToggleInbox,
        ToggleDatabase,
        ZoomWindow,
        ToggleFullScreen,
        ToggleExamples,
        ToggleRealtime,
        ToggleGrpc,
        ToggleKafka,
        ToggleMessaging,
        ToggleSafety,
        ToggleMock,
        ToggleProxy,
        ToggleNetCheck,
        PreviewRequest,
        ToggleNetLog,
        ToggleConnections,
        SaveExample,
        CopyAsCurl,
        GetOAuthToken,
        OpenAppSettings,
        ReportProblem,
        RequestFeature,
        ShowAbout,
        ShowCollections,
        ShowEnvironments,
        ShowConnections,
        ShowHistory,
        // Viewer-local
        ViewerCopy,
        ViewerSelectAll,
        FindNext,
        FindPrev,
    ]
);

actions!(
    rigel_tabs,
    [Tab1, Tab2, Tab3, Tab4, Tab5, Tab6, Tab7, Tab8, Tab9]
);

/// Key context of the whole window.
pub const APP_CTX: &str = "RigelApp";
/// Key context of the response viewer.
pub const VIEWER_CTX: &str = "RigelViewer";

/// Next collection tab: ⌃⌘] on macOS, Ctrl+Alt+] on Windows and Linux (a binding and the
/// palette's hint: `secondary` is ⌘ on macOS).
pub const NEXT_COLLECTION_KEYS: &str = if cfg!(target_os = "macos") {
    "ctrl-secondary-]"
} else {
    "ctrl-alt-]"
};
/// Previous collection tab: ⌃⌘[ on macOS, Ctrl+Alt+[ elsewhere.
pub const PREV_COLLECTION_KEYS: &str = if cfg!(target_os = "macos") {
    "ctrl-secondary-["
} else {
    "ctrl-alt-["
};

/// The next / previous collection shortcut as shown in tooltips (`⌃⌘]` or `Ctrl+Alt+]`).
pub fn collection_keys_label(next: bool) -> &'static str {
    match (cfg!(target_os = "macos"), next) {
        (true, true) => "⌃⌘]",
        (true, false) => "⌃⌘[",
        (false, true) => "Ctrl+Alt+]",
        (false, false) => "Ctrl+Alt+[",
    }
}

/// Keys of the navigation rail's sections, in rail order (Collections, Environments,
/// Connections, History): ⌃⌘1…4 on macOS, Ctrl+Alt+1…4 elsewhere (ADR 0032).
pub const SECTION_KEYS: [&str; 4] = if cfg!(target_os = "macos") {
    [
        "ctrl-secondary-1",
        "ctrl-secondary-2",
        "ctrl-secondary-3",
        "ctrl-secondary-4",
    ]
} else {
    ["ctrl-alt-1", "ctrl-alt-2", "ctrl-alt-3", "ctrl-alt-4"]
};

/// Section key `n` (0-based) as shown in tooltips (`⌃⌘1` or `Ctrl+Alt+1`).
pub fn section_keys_label(n: usize) -> String {
    if cfg!(target_os = "macos") {
        format!("⌃⌘{}", n + 1)
    } else {
        format!("Ctrl+Alt+{}", n + 1)
    }
}

/// Register all key bindings. `secondary` is Cmd on macOS, Ctrl elsewhere.
pub fn bind(cx: &mut App) {
    let app = Some(APP_CTX);
    cx.bind_keys([
        KeyBinding::new("secondary-q", Quit, None),
        KeyBinding::new("secondary-o", OpenFolder, app),
        KeyBinding::new("secondary-n", NewRequest, app),
        KeyBinding::new("secondary-shift-n", NewFolder, app),
        KeyBinding::new("secondary-w", CloseTab, app),
        KeyBinding::new("secondary-enter", Send, app),
        KeyBinding::new("secondary-.", CancelRequest, app),
        KeyBinding::new("secondary-s", Save, app),
        KeyBinding::new("secondary-shift-s", SaveAs, app),
        KeyBinding::new("secondary-alt-s", SaveAll, app),
        KeyBinding::new("secondary-l", FocusUrl, app),
        KeyBinding::new("secondary-shift-f", FocusFilter, app),
        KeyBinding::new("secondary-b", ToggleSidebar, app),
        KeyBinding::new("secondary-\\", ToggleSplit, app),
        KeyBinding::new("ctrl-tab", NextTab, app),
        KeyBinding::new("ctrl-shift-tab", PrevTab, app),
        KeyBinding::new("secondary-alt-right", NextTab, app),
        KeyBinding::new("secondary-alt-left", PrevTab, app),
        KeyBinding::new(NEXT_COLLECTION_KEYS, NextCollection, app),
        KeyBinding::new(PREV_COLLECTION_KEYS, PrevCollection, app),
        KeyBinding::new(SECTION_KEYS[0], ShowCollections, app),
        KeyBinding::new(SECTION_KEYS[1], ShowEnvironments, app),
        KeyBinding::new(SECTION_KEYS[2], ShowConnections, app),
        KeyBinding::new(SECTION_KEYS[3], ShowHistory, app),
        KeyBinding::new("secondary-shift-p", OpenPalette, app),
        KeyBinding::new("secondary-k", OpenPalette, app),
        KeyBinding::new("secondary-=", ZoomIn, app),
        KeyBinding::new("secondary-+", ZoomIn, app),
        KeyBinding::new("secondary--", ZoomOut, app),
        KeyBinding::new("secondary-0", ZoomReset, app),
        KeyBinding::new("secondary-shift-=", UiZoomIn, app),
        KeyBinding::new("secondary-shift-+", UiZoomIn, app),
        KeyBinding::new("secondary-shift--", UiZoomOut, app),
        KeyBinding::new("secondary-shift-_", UiZoomOut, app),
        KeyBinding::new("secondary-f", FindInResponse, app),
        KeyBinding::new("ctrl-cmd-f", ToggleFullScreen, app),
        KeyBinding::new("escape", Escape, app),
        KeyBinding::new("secondary-alt-r", ToggleRunner, app),
        KeyBinding::new("secondary-alt-u", ToggleRuns, app),
        KeyBinding::new("secondary-alt-l", ToggleLoad, app),
        KeyBinding::new("secondary-shift-y", ToggleHistory, app),
        KeyBinding::new("secondary-alt-c", ToggleConsole, app),
        KeyBinding::new("secondary-shift-i", ToggleImport, app),
        KeyBinding::new("secondary-shift-e", ToggleExport, app),
        KeyBinding::new("secondary-shift-c", ToggleCodegen, app),
        KeyBinding::new("secondary-,", OpenAppSettings, app),
        KeyBinding::new("secondary-alt-m", ToggleInbox, app),
        KeyBinding::new("secondary-alt-d", ToggleDatabase, app),
        KeyBinding::new("secondary-alt-w", ToggleRealtime, app),
        KeyBinding::new("secondary-alt-g", ToggleGrpc, app),
        KeyBinding::new("secondary-alt-k", ToggleKafka, app),
        KeyBinding::new("secondary-alt-q", ToggleMessaging, app),
        KeyBinding::new("secondary-alt-y", ToggleSafety, app),
        KeyBinding::new("secondary-alt-s", ToggleMock, app),
        KeyBinding::new("secondary-alt-p", ToggleProxy, app),
        KeyBinding::new("secondary-alt-n", ToggleNetCheck, app),
        KeyBinding::new("secondary-shift-enter", PreviewRequest, app),
        KeyBinding::new("secondary-shift-l", ToggleNetLog, app),
        KeyBinding::new("secondary-1", Tab1, app),
        KeyBinding::new("secondary-2", Tab2, app),
        KeyBinding::new("secondary-3", Tab3, app),
        KeyBinding::new("secondary-4", Tab4, app),
        KeyBinding::new("secondary-5", Tab5, app),
        KeyBinding::new("secondary-6", Tab6, app),
        KeyBinding::new("secondary-7", Tab7, app),
        KeyBinding::new("secondary-8", Tab8, app),
        KeyBinding::new("secondary-9", Tab9, app),
        KeyBinding::new("secondary-c", ViewerCopy, Some(VIEWER_CTX)),
        KeyBinding::new("secondary-a", ViewerSelectAll, Some(VIEWER_CTX)),
        KeyBinding::new("secondary-g", FindNext, Some(VIEWER_CTX)),
        KeyBinding::new("secondary-shift-g", FindPrev, Some(VIEWER_CTX)),
    ]);
    crate::widgets::editor::bind(cx);
}
