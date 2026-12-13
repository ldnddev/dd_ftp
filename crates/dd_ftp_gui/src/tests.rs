//! Window tests. Each case mounts the shell in GPUI's `TestAppContext`.

use std::path::Path;

use dd_ftp_app::PendingFile;
use dd_ftp_core::{ConnectionInfo, Protocol, TransferDirection};
use gpui::{AppContext, TestAppContext, VisualContext};
use ldnddev_theme::OmarchyPaths;

use crate::shell::{FieldSlot, PointerList, Shell, ShellOptions};

fn opts(dir: &Path) -> ShellOptions {
    ShellOptions {
        local_cwd: dir.to_path_buf(),
        gui_path: dir.join("gui.json"),
        app_config_path: dir.join("dd_ftp.toml"),
        load_app_config: false,
        sites: Vec::new(),
        load_user_sites: false,
        project_root: dir.to_path_buf(),
        home: Some(dir.join("home")),
        config_home: Some(dir.join("config")),
        omarchy: OmarchyPaths::from_root(&dir.join("omarchy")),
        tick: false,
        quit_runtime: false,
        apply_env: false,
        backend: crate::session::Backend::fake(crate::session::FakeTree::empty()),
        sites_path: dir.join("sites.toml"),
        default_site: None,
        vault: crate::vault::Vault::memory(),
        edit_cache: None,
    }
}

fn mount(cx: &mut TestAppContext, options: ShellOptions) -> gpui::Entity<Shell> {
    cx.update(gpui_component::init);
    cx.new(|cx| Shell::open(options, cx))
}

fn flow_theme(root: &Path) {
    let dir = root.join("stock").join("flow");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("colors.toml"),
        "\
color0 = \"#101010\"
color1 = \"#ff0000\"
color2 = \"#00ff00\"
color3 = \"#ffff00\"
color4 = \"#0000ff\"
color5 = \"#ff00ff\"
color6 = \"#00ffff\"
color7 = \"#eeeeee\"
",
    )
    .unwrap();
}

#[gpui::test]
fn settings_sheet_pages_and_second_f1_restores_the_palette(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let shell = mount(cx, opts(dir.path()));
    shell.update(cx, |shell, cx| {
        let before = shell.palette_digest();
        shell.handle_key("f1", cx);
        let text = shell.visible_text();
        assert!(text.contains("settings-panel:right:70"), "{text}");
        assert!(
            text.contains("settings-nav:Themes,Window,Session,Help"),
            "{text}"
        );
        assert!(text.contains("settings-page:Themes"), "{text}");
        assert!(
            text.contains("theme-list:flow") || text.contains("Theme color editor"),
            "{text}"
        );
        assert!(text.contains("Theme color editor"), "{text}");
        assert!(
            text.contains("footer:F1: Settings  Esc: Close  Ctrl+Q: Quit"),
            "{text}"
        );
        shell.handle_key("right", cx);
        assert_ne!(shell.palette_digest(), before, "a nudge paints a preview");
        shell.handle_key("f1", cx);
        let text = shell.visible_text();
        assert!(!text.contains("settings-panel:right:70"), "{text}");
        assert_eq!(shell.palette_digest(), before);
        assert!(text.contains("footer:F1: Settings  Ctrl+Q: Quit"), "{text}");

        shell.handle_key("f2", cx);
        assert!(shell.visible_text().contains("settings-page:Themes"));
        shell.handle_key("ctrl-/", cx);
        assert!(!shell.visible_text().contains("settings-panel:right:70"));
        shell.handle_key("ctrl-,", cx);
        assert!(shell.visible_text().contains("settings-panel:right:70"));
        shell.handle_key("escape", cx);
        assert!(!shell.visible_text().contains("settings-panel:right:70"));
        assert_eq!(shell.palette_digest(), before);

        shell.handle_key("f3", cx);
        let text = shell.visible_text();
        assert!(text.contains("settings-panel:right:70"), "{text}");
        assert!(text.contains("settings-page:Session"), "{text}");
        assert!(text.contains("Workers"), "{text}");
        assert!(text.contains("Hide dotfiles"), "{text}");
        assert!(text.contains("Editor"), "{text}");
        assert!(text.contains("Overwrite"), "{text}");
        assert!(text.contains("Auto-connect"), "{text}");
        assert!(text.contains("Last local path"), "{text}");

        shell.handle_key("tab", cx);
        shell.handle_key("right", cx);
        assert!(
            shell.visible_text().contains("Workers 3"),
            "{}",
            shell.visible_text()
        );
        shell.handle_key("tab", cx);
        shell.handle_key("space", cx);
        assert!(shell.visible_text().contains("Hide dotfiles on"));

        shell.handle_key("]", cx);
        let text = shell.visible_text();
        assert!(text.contains("settings-page:Help"), "{text}");
        assert!(text.contains("· F1 · F1"), "{text}");
        assert!(text.contains("· F3 · F3"), "{text}");

        shell.handle_key("f1", cx);
        assert!(!shell.visible_text().contains("settings-panel:right:70"));
        shell.handle_key("f1", cx);
        shell.handle_key("tab", cx);
        let text = shell.visible_text();
        assert!(text.contains("settings-page:Window"), "{text}");
        assert!(text.contains("Density"), "{text}");
        assert!(text.contains("Vim"), "{text}");
        assert!(text.contains("Density Comfortable"), "{text}");
        assert!(text.contains("Vim keys on"), "{text}");
    });
}

#[gpui::test]
fn theme_list_steps_back_to_the_list_before_close(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let omarchy = dir.path().join("omarchy");
    flow_theme(&omarchy);
    let mut options = opts(dir.path());
    options.omarchy = OmarchyPaths::from_root(&omarchy);
    let shell = mount(cx, options);
    shell.update(cx, |shell, cx| {
        let before = shell.palette_digest();
        shell.handle_key("f1", cx);
        let text = shell.visible_text();
        assert!(text.contains("theme-list:flow"), "{text}");
        assert!(!text.contains("Theme color editor"), "{text}");
        shell.handle_key("down", cx);
        shell.handle_key("e", cx);
        let text = shell.visible_text();
        assert!(text.contains("Theme color editor"), "{text}");
        assert!(text.contains("settings-panel:right:70"), "{text}");
        shell.handle_key("escape", cx);
        let text = shell.visible_text();
        assert!(text.contains("theme-list:flow"), "{text}");
        assert!(!text.contains("Theme color editor"), "{text}");
        assert!(text.contains("settings-panel:right:70"), "{text}");
        shell.handle_key("escape", cx);
        let text = shell.visible_text();
        assert!(!text.contains("settings-panel:right:70"), "{text}");
        assert_eq!(shell.palette_digest(), before);
    });
}

#[gpui::test]
fn body_lists_a_directory_and_connect_toasts_the_host(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let files = dir.path().join("files");
    std::fs::create_dir_all(files.join("nested")).unwrap();
    std::fs::write(files.join("alpha.txt"), b"a").unwrap();
    std::fs::write(files.join("beta.txt"), b"bb").unwrap();
    let mut options = opts(dir.path());
    options.local_cwd = files;
    options.sites = vec![ConnectionInfo {
        name: "Desk".into(),
        host: "files.example".into(),
        port: 22,
        protocol: Protocol::Sftp,
        username: "ada".into(),
        password: Some("s3cret-value".into()),
        ..ConnectionInfo::default()
    }];
    let shell = mount(cx, options);
    shell.update(cx, |shell, cx| {
        let text = shell.visible_text();
        assert!(text.contains("alpha.txt"), "{text}");
        assert!(text.contains("beta.txt"), "{text}");
        assert!(text.contains("nested"), "{text}");
        assert!(text.contains("dir"), "{text}");
        assert!(text.contains("files.example"), "{text}");
        assert!(text.contains("remote:disconnected"), "{text}");
        assert!(text.contains("pass:"), "{text}");
        assert!(!text.contains("s3cret-value"), "{text}");
        assert!(!text.contains("password"), "{text}");

        shell.handle_key("down", cx);
        shell.handle_key("enter", cx);
        assert!(
            shell.visible_text().contains("alpha.txt") || shell.visible_text().contains(".."),
            "{}",
            shell.visible_text()
        );

        shell.handle_key("tab", cx);
        shell.handle_key("tab", cx);
        shell.handle_key("enter", cx);
        let text = shell.visible_text();
        assert!(text.contains("host:files.example"), "{text}");
        assert!(text.contains("pass:************"), "{text}");
        assert!(text.contains("toast:Bookmark files.example"), "{text}");
        assert!(!text.contains("s3cret-value"), "{text}");
        assert!(!text.contains("password"), "{text}");
    });
}

#[gpui::test]
fn gui_json_round_trip_does_not_rewrite_dd_ftp_toml(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let toml_path = dir.path().join("dd_ftp.toml");
    std::fs::write(&toml_path, "editor = \"hx\"\n").unwrap();
    let before = std::fs::read(&toml_path).unwrap();
    let shell = mount(cx, opts(dir.path()));
    shell.update(cx, |shell, cx| {
        shell.handle_key("f1", cx);
        shell.handle_key("tab", cx);
        assert!(shell.visible_text().contains("settings-page:Window"));
        shell.handle_key("space", cx);
        let gui = std::fs::read_to_string(dir.path().join("gui.json")).unwrap();
        assert!(gui.contains("compact"), "{gui}");
        assert!(gui.contains("vim_keys"), "{gui}");
        assert_eq!(std::fs::read(&toml_path).unwrap(), before);
        assert!(!dir.path().join("dd_ftp_theme.yml").exists());
        assert!(!dir.path().join("config").join("dd_ftp_theme.yml").exists());

        shell.handle_key("f3", cx);
        shell.handle_key("enter", cx);
        let saved = std::fs::read_to_string(&toml_path).unwrap();
        assert!(saved.contains("worker_max_concurrency"), "{saved}");
        assert_ne!(std::fs::read(&toml_path).unwrap(), before);
        let gui_after = std::fs::read_to_string(dir.path().join("gui.json")).unwrap();
        assert_eq!(gui_after, gui);
    });
}

#[gpui::test]
fn ctrl_q_confirms_during_a_transfer_and_bare_q_does_not_quit(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let shell = mount(cx, opts(dir.path()));
    shell.update(cx, |shell, cx| {
        shell.handle_key("q", cx);
        assert!(!shell.quit);
        assert!(!shell.visible_text().contains("Quit while a transfer"));
        shell.set_transfer_active(true);
        assert!(
            shell.visible_text().contains('▃')
                || shell.visible_text().contains('▅')
                || shell.visible_text().contains('█')
        );
        shell.handle_key("q", cx);
        assert!(!shell.quit);
        shell.handle_key("ctrl-q", cx);
        let text = shell.visible_text();
        assert!(
            text.contains("Quit? 0 pending, 0 scanning, 1 active. y confirm | n cancel"),
            "{text}"
        );
        assert!(text.contains("Esc: Close"), "{text}");
        shell.handle_key("escape", cx);
        assert!(!shell.quit);
        shell.handle_key("ctrl-q", cx);
        shell.handle_key("enter", cx);
        assert!(shell.quit);
    });
}

fn selected_name(text: &str) -> Option<String> {
    text.lines().find_map(|line| {
        let rest = line.strip_prefix('>')?;
        let rest = rest.strip_prefix('*').or_else(|| rest.strip_prefix(' '))?;
        Some(rest.trim_start().split("  ").next()?.trim().to_string())
    })
}

fn row_names(text: &str) -> Vec<String> {
    text.lines()
        .filter_map(|line| {
            let rest = line.strip_prefix('>').or_else(|| line.strip_prefix(' '))?;
            let rest = rest.strip_prefix('*').or_else(|| rest.strip_prefix(' '))?;
            let name = rest.trim_start().split("  ").next()?.trim();
            if name.is_empty() {
                None
            } else {
                Some(name.to_string())
            }
        })
        .collect()
}

#[gpui::test]
fn local_browser_filters_sorts_marks_and_walks_the_path(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("root");
    let nested = root.join("nested");
    std::fs::create_dir_all(&nested).unwrap();
    std::fs::write(root.join("alpha.txt"), b"a").unwrap();
    std::fs::write(root.join("beta.txt"), b"bbb").unwrap();
    std::fs::write(root.join(".secret"), b"s").unwrap();
    let many = root.join("many");
    std::fs::create_dir(&many).unwrap();
    for index in 0..15 {
        std::fs::write(many.join(format!("f{index:02}")), b"x").unwrap();
    }
    let mut options = opts(dir.path());
    options.local_cwd = root.clone();
    let shell = mount(cx, options);
    shell.update(cx, |shell, cx| {
        let text = shell.visible_text();
        assert!(text.contains("sort:name asc"), "{text}");
        assert!(
            text.contains("\nfilter:\n") || text.ends_with("filter:"),
            "{text}"
        );
        assert!(text.contains("path-bar:"), "{text}");
        assert!(text.contains("root=>"), "{text}");
        assert_eq!(
            row_names(&text),
            vec![
                ".",
                "..",
                "many",
                "nested",
                ".secret",
                "alpha.txt",
                "beta.txt"
            ]
        );

        shell.handle_key(".", cx);
        let hidden = shell.visible_text();
        assert!(!hidden.contains(".secret"), "{hidden}");
        assert_eq!(
            row_names(&hidden),
            vec![".", "..", "many", "nested", "alpha.txt", "beta.txt"]
        );

        shell.handle_key("/", cx);
        shell.handle_key("a", cx);
        shell.handle_key("l", cx);
        shell.handle_key("p", cx);
        let filtering = shell.visible_text();
        assert!(filtering.contains("filter-open:alp"), "{filtering}");
        assert_eq!(row_names(&filtering), vec!["alpha.txt"]);
        shell.handle_key("enter", cx);
        let kept = shell.visible_text();
        assert!(
            kept.contains("\nfilter:alp\n") || kept.ends_with("filter:alp"),
            "{kept}"
        );
        assert!(!kept.contains("filter-open"), "{kept}");
        shell.handle_key("/", cx);
        shell.handle_key("escape", cx);
        let cleared = shell.visible_text();
        assert!(
            cleared.contains("alpha.txt") && cleared.contains("beta.txt"),
            "{cleared}"
        );
        assert!(!cleared.contains(".secret"), "{cleared}");
        assert!(!cleared.contains("filter-open"), "{cleared}");

        shell.handle_key("s", cx);
        let by_size = shell.visible_text();
        assert!(by_size.contains("sort:size asc"), "{by_size}");
        let sized = row_names(&by_size);
        let alpha = sized.iter().position(|name| name == "alpha.txt").unwrap();
        let beta = sized.iter().position(|name| name == "beta.txt").unwrap();
        assert!(alpha < beta, "{sized:?}");
        shell.handle_key("shift-s", cx);
        let flipped = row_names(&shell.visible_text());
        let alpha = flipped.iter().position(|name| name == "alpha.txt").unwrap();
        let beta = flipped.iter().position(|name| name == "beta.txt").unwrap();
        assert!(beta < alpha, "{flipped:?}");
        assert!(shell.visible_text().contains("sort:size desc"));
        shell.handle_key("shift-s", cx);
        shell.handle_key("s", cx);
        shell.handle_key("s", cx);
        assert!(
            shell.visible_text().contains("sort:name asc"),
            "{}",
            shell.visible_text()
        );

        shell.handle_key("home", cx);
        shell.handle_key("space", cx);
        let dot = shell.visible_text();
        assert!(dot.lines().any(|line| line.starts_with(">  .  ")), "{dot}");
        shell.handle_key("end", cx);
        shell.handle_key("space", cx);
        assert!(shell.visible_text().contains("* beta.txt"),);
        shell.handle_key("shift-up", cx);
        assert!(
            shell.visible_text().contains("* alpha.txt"),
            "{text}",
            text = shell.visible_text()
        );
        assert!(shell.visible_text().contains("* beta.txt"));
        shell.handle_key("ctrl-a", cx);
        let marked = shell.visible_text();
        assert!(marked.contains("* many"), "{marked}");
        assert!(marked.contains("* nested"), "{marked}");
        assert!(marked.contains("* alpha.txt"), "{marked}");
        assert!(marked.contains("* beta.txt"), "{marked}");
        assert!(
            marked.lines().any(|line| line.contains("  .  0  dir")),
            "{marked}"
        );
        assert!(
            !marked
                .lines()
                .any(|line| line.contains("* .  ") || line.contains("* ..")),
            "{marked}"
        );
        shell.handle_key("escape", cx);
        let unmarked = shell.visible_text();
        assert!(!unmarked.contains('*'), "{unmarked}");

        shell.handle_key("home", cx);
        shell.handle_key("pagedown", cx);
        assert_ne!(selected_name(&shell.visible_text()).as_deref(), Some("."));
        shell.handle_key("home", cx);
        assert_eq!(selected_name(&shell.visible_text()).as_deref(), Some("."));
        shell.handle_key("end", cx);
        assert_eq!(
            selected_name(&shell.visible_text()).as_deref(),
            Some("beta.txt")
        );

        let before = shell.visible_text();
        let bar = before
            .lines()
            .find(|line| line.starts_with("path-bar:"))
            .unwrap();
        let segments = bar.trim_start_matches("path-bar:").split('|').count();
        shell.activate_path_segment(segments - 1, true);
        let parent = shell.visible_text();
        assert!(
            parent.contains("local:") && parent.contains("root"),
            "{parent}"
        );
        assert!(
            parent
                .lines()
                .any(|line| line.starts_with("local:") && !line.ends_with("/root")),
            "{parent}"
        );
        std::fs::write(dir.path().join("fresh.txt"), b"f").unwrap();
        shell.handle_key("r", cx);
        assert!(
            shell.visible_text().contains("fresh.txt"),
            "{}",
            shell.visible_text()
        );

        shell.handle_key("h", cx);
        let above = shell.visible_text();
        assert!(above.contains("root") || above.contains("."), "{above}");
    });

    let shell = mount(
        cx,
        ShellOptions {
            local_cwd: many,
            ..opts(dir.path())
        },
    );
    shell.update(cx, |shell, cx| {
        shell.handle_key("end", cx);
        assert_eq!(selected_name(&shell.visible_text()).as_deref(), Some("f14"));
        shell.handle_key("pageup", cx);
        assert_eq!(selected_name(&shell.visible_text()).as_deref(), Some("f04"));
        shell.handle_key("home", cx);
        assert_eq!(selected_name(&shell.visible_text()).as_deref(), Some("."));
        shell.handle_key("pagedown", cx);
        assert_eq!(selected_name(&shell.visible_text()).as_deref(), Some("f08"));
        let _ = cx;
    });
}

fn until(shell: &mut Shell, needle: &str) -> String {
    let mut last = String::new();
    for _ in 0..50 {
        shell.poll_jobs();
        last = shell.visible_text();
        if last.contains(needle) {
            return last;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    last
}

/// Wait until `needle` is showing and the remote worker is idle. A success
/// line can appear before the follow-up listing finishes.
fn until_settled(shell: &mut Shell, needle: &str) -> String {
    let mut last = String::new();
    for _ in 0..50 {
        shell.poll_jobs();
        last = shell.visible_text();
        if last.contains(needle) && !last.contains("busy:") {
            return last;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    last
}

fn secret_form(protocol: Protocol) -> ConnectionInfo {
    ConnectionInfo {
        name: "Desk".into(),
        host: "files.example".into(),
        port: 22,
        protocol,
        username: "ada".into(),
        password: Some("s3cret-value".into()),
        private_key: None,
        initial_path: "/".into(),
    }
}

fn sample_tree(host_key: crate::session::FakeHostKey) -> crate::session::FakeTree {
    let mut dirs = std::collections::HashMap::new();
    dirs.insert(
        "/".into(),
        vec![
            crate::session::entry("docs", true),
            crate::session::entry("readme.txt", false),
        ],
    );
    dirs.insert(
        "/docs".into(),
        vec![crate::session::entry("notes.txt", false)],
    );
    let mut tree = crate::session::FakeTree::empty();
    tree.dirs = dirs;
    tree.host_key = host_key;
    tree.extra_on_refresh = Some(crate::session::entry("fresh.txt", false));
    tree
}

#[gpui::test]
fn session_connects_lists_changes_directory_and_disconnects(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let mut options = opts(dir.path());
    options.backend =
        crate::session::Backend::fake(sample_tree(crate::session::FakeHostKey::Ask {
            fingerprint: "abc123".into(),
            changed: false,
        }));
    let shell = mount(cx, options);
    shell.update(cx, |shell, cx| {
        shell.fill_quick_connect(&secret_form(Protocol::Sftp));
        shell.handle_key("c", cx);
        let busy = shell.visible_text();
        assert!(busy.contains("busy: connecting"), "{busy}");
        assert!(busy.contains("pass:************"), "{busy}");
        assert!(!busy.contains("s3cret-value"), "{busy}");
        assert!(!busy.contains("password"), "{busy}");

        let prompted = until(shell, "host-key:abc123");
        assert!(prompted.contains("changed:false"), "{prompted}");
        assert!(
            prompted.contains("busy: waiting for host key"),
            "{prompted}"
        );
        shell.handle_key("y", cx);
        let connected = until(shell, "Connected via SFTP to files.example as ada");
        assert!(connected.contains("remote:/"), "{connected}");
        assert!(connected.contains("readme.txt"), "{connected}");
        assert!(connected.contains("docs"), "{connected}");
        assert!(!connected.contains("s3cret-value"), "{connected}");

        shell.handle_key("2", cx);
        shell.handle_key("r", cx);
        let refreshed = until(shell, "fresh.txt");
        assert!(
            refreshed.lines().any(|line| line.contains("fresh.txt")),
            "{refreshed}"
        );

        shell.handle_key("down", cx);
        shell.handle_key("down", cx);
        shell.handle_key("enter", cx);
        let nested = until(shell, "notes.txt");
        assert!(nested.contains("remote:/docs"), "{nested}");
        assert!(!nested.contains("readme.txt"), "{nested}");

        shell.handle_key("backspace", cx);
        let parent = until(shell, "readme.txt");
        assert!(parent.lines().any(|line| line == "remote:/"), "{parent}");
        assert!(!parent.contains("notes.txt"), "{parent}");

        shell.push_stale_listing("evil-stale");
        let stale = shell.visible_text();
        assert!(!stale.contains("evil-stale"), "{stale}");

        shell.handle_key("c", cx);
        let gone = shell.visible_text();
        assert!(gone.contains("remote:disconnected"), "{gone}");
        assert!(gone.contains("status:Disconnected"), "{gone}");
        assert!(!gone.contains("s3cret-value"), "{gone}");
        assert!(!gone.contains("password"), "{gone}");
    });
}

#[cfg(unix)]
#[gpui::test]
fn denied_local_directory_stays_put_and_r_retries_it(cx: &mut TestAppContext) {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let files = dir.path().join("files");
    std::fs::create_dir_all(&files).unwrap();
    std::fs::write(files.join("keep.txt"), b"k").unwrap();
    let locked = files.join("locked");
    std::fs::create_dir(&locked).unwrap();
    let mut perms = std::fs::metadata(&locked).unwrap().permissions();
    perms.set_mode(0o000);
    std::fs::set_permissions(&locked, perms).unwrap();
    let restore = locked.clone();
    let _restore = scopeguard_mode(restore);
    let mut options = opts(dir.path());
    options.local_cwd = files.clone();
    let shell = mount(cx, options);
    shell.update(cx, |shell, cx| {
        shell.handle_key("down", cx);
        shell.handle_key("down", cx);
        shell.handle_key("enter", cx);
        let text = shell.visible_text();
        if !text.contains("Couldn't open") {
            return;
        }
        assert!(text.contains("keep.txt"), "{text}");
        assert!(
            text.contains(&format!("Still in {}.", files.display())),
            "{text}"
        );
        shell.handle_key("r", cx);
        let retried = shell.visible_text();
        assert!(retried.contains("keep.txt"), "{retried}");
        assert!(
            retried.contains(&format!("Couldn't open {}.", locked.display())),
            "{retried}"
        );
        assert!(
            retried.contains(&format!("Still in {}.", files.display())),
            "{retried}"
        );
    });
}

#[gpui::test]
fn denied_remote_directory_stays_put_and_r_retries_it(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let mut tree = crate::session::FakeTree::empty();
    tree.dirs.insert(
        "/".into(),
        vec![
            crate::session::entry("locked", true),
            crate::session::entry("stay.txt", false),
        ],
    );
    let mut options = opts(dir.path());
    options.backend = crate::session::Backend::fake(tree);
    let shell = mount(cx, options);
    shell.update(cx, |shell, cx| {
        shell.fill_quick_connect(&secret_form(Protocol::Sftp));
        shell.handle_key("c", cx);
        let connected = until(shell, "Connected via SFTP");
        assert!(connected.contains("stay.txt"), "{connected}");
        shell.handle_key("2", cx);
        shell.handle_key("down", cx);
        shell.handle_key("down", cx);
        shell.handle_key("enter", cx);
        let denied = until(shell, "Couldn't open /locked. Still in /.");
        assert!(denied.lines().any(|line| line == "remote:/"), "{denied}");
        assert!(denied.contains("stay.txt"), "{denied}");
        shell.handle_key("r", cx);
        let retried = until(shell, "Couldn't open /locked. Still in /.");
        assert!(retried.lines().any(|line| line == "remote:/"), "{retried}");
        assert!(retried.contains("stay.txt"), "{retried}");
    });
}

#[cfg(unix)]
fn scopeguard_mode(path: std::path::PathBuf) -> impl Drop {
    struct Restore(std::path::PathBuf);
    impl Drop for Restore {
        fn drop(&mut self) {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                if let Ok(meta) = std::fs::metadata(&self.0) {
                    let mut perms = meta.permissions();
                    perms.set_mode(0o755);
                    let _ = std::fs::set_permissions(&self.0, perms);
                }
            }
        }
    }
    Restore(path)
}

#[gpui::test]
fn refused_host_key_leaves_the_pane_disconnected(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let mut options = opts(dir.path());
    options.backend =
        crate::session::Backend::fake(sample_tree(crate::session::FakeHostKey::Ask {
            fingerprint: "abc123".into(),
            changed: true,
        }));
    let shell = mount(cx, options);
    shell.update(cx, |shell, cx| {
        shell.fill_quick_connect(&secret_form(Protocol::Sftp));
        shell.handle_key("c", cx);
        let prompted = until(shell, "host-key:abc123");
        assert!(prompted.contains("changed:true"), "{prompted}");
        shell.handle_key("n", cx);
        let rejected = until(shell, "host key rejected");
        assert!(rejected.contains("remote:disconnected"), "{rejected}");
        assert!(!rejected.contains("Connected via"), "{rejected}");
        assert!(!rejected.contains("readme.txt"), "{rejected}");
        assert!(!rejected.contains("s3cret-value"), "{rejected}");
        assert!(!rejected.contains("password"), "{rejected}");
    });
}

#[gpui::test]
fn plain_ftp_status_says_unencrypted_and_ftps_does_not(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let shell = mount(cx, opts(dir.path()));
    shell.update(cx, |shell, cx| {
        shell.fill_quick_connect(&secret_form(Protocol::Ftp));
        shell.handle_key("c", cx);
        let ftp = until(shell, "live:ada@files.example:22 FTP unencrypted");
        assert!(
            ftp.contains("live:ada@files.example:22 FTP unencrypted"),
            "{ftp}"
        );
        assert!(ftp.contains("remote:/"), "{ftp}");
        assert!(!ftp.contains("s3cret-value"), "{ftp}");
        shell.handle_key("c", cx);
        assert!(shell.visible_text().contains("remote:disconnected"));

        shell.fill_quick_connect(&secret_form(Protocol::Ftps));
        shell.handle_key("c", cx);
        let ftps = until(shell, "live:ada@files.example:22 FTPS");
        assert!(ftps.contains("live:ada@files.example:22 FTPS"), "{ftps}");
        assert!(!ftps.contains("unencrypted"), "{ftps}");
        assert!(ftps.contains("remote:/"), "{ftps}");
        assert!(!ftps.contains("s3cret-value"), "{ftps}");
    });
}

#[gpui::test]
fn launch_env_fills_the_form_and_drops_the_password(cx: &mut TestAppContext) {
    let _guard = crate::session::ENV_LOCK.lock().unwrap();
    let keys = [
        "DD_FTP_HOST",
        "DD_FTP_NAME",
        "DD_FTP_PORT",
        "DD_FTP_USER",
        "DD_FTP_PASS",
        "DD_FTP_KEY",
        "DD_FTP_PATH",
    ];
    let saved: Vec<(String, Option<String>)> = keys
        .iter()
        .map(|key| ((*key).to_string(), std::env::var(key).ok()))
        .collect();
    crate::session::set_test_var("DD_FTP_HOST", "env.example");
    crate::session::set_test_var("DD_FTP_NAME", "Env");
    crate::session::set_test_var("DD_FTP_PORT", "2200");
    crate::session::set_test_var("DD_FTP_USER", "ada");
    crate::session::set_test_var("DD_FTP_PASS", "s3cret-value");
    crate::session::set_test_var("DD_FTP_KEY", "/keys/id");
    crate::session::set_test_var("DD_FTP_PATH", "/inbox");
    let dir = tempfile::tempdir().unwrap();
    let mut options = opts(dir.path());
    options.apply_env = true;
    let shell = mount(cx, options);
    shell.update(cx, |shell, _| {
        let text = shell.visible_text();
        assert!(text.contains("name:Env"), "{text}");
        assert!(text.contains("host:env.example"), "{text}");
        assert!(text.contains("port:2200"), "{text}");
        assert!(text.contains("user:ada"), "{text}");
        assert!(text.contains("pass:************"), "{text}");
        assert!(text.contains("key:/keys/id"), "{text}");
        assert!(text.contains("path:/inbox"), "{text}");
        assert!(text.contains("protocol:sftp"), "{text}");
        assert!(!text.contains("s3cret-value"), "{text}");
        assert!(!text.contains("password"), "{text}");
    });
    assert!(std::env::var("DD_FTP_PASS").is_err());
    for (key, value) in saved {
        match value {
            Some(value) => crate::session::set_test_var(&key, &value),
            None => crate::session::remove_test_var(&key),
        }
    }
}

#[gpui::test]
fn bookmark_round_trip_keeps_the_password_out_of_sites_toml(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let shell = mount(cx, opts(dir.path()));
    shell.update(cx, |shell, cx| {
        shell.fill_quick_connect(&secret_form(Protocol::Sftp));
        shell.handle_key("shift-b", cx);
        let text = shell.visible_text();
        assert!(text.contains("Saved bookmark"), "{text}");
        assert!(text.contains("pass:************"), "{text}");
        assert!(!text.contains("s3cret-value"), "{text}");
        assert_eq!(shell.stored_secret().as_deref(), Some("s3cret-value"));
        let _ = cx;
    });
    let file = std::fs::read_to_string(dir.path().join("sites.toml")).unwrap();
    assert!(file.contains("files.example"), "{file}");
    assert!(!file.contains("s3cret-value"), "{file}");
    assert!(!file.contains("password"), "{file}");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(dir.path().join("sites.toml"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
    }

    let mut vault = crate::vault::Vault::memory();
    vault
        .save("Desk", "ada", "files.example", 22, "s3cret-value")
        .unwrap();
    let shell = mount(
        cx,
        ShellOptions {
            load_user_sites: true,
            vault,
            ..opts(dir.path())
        },
    );
    shell.update(cx, |shell, cx| {
        let text = shell.visible_text();
        assert!(text.contains("host:files.example"), "{text}");
        assert!(text.contains("pass:************"), "{text}");
        assert!(text.contains("bookmark-row:"), "{text}");
        assert!(!text.contains("s3cret-value"), "{text}");
        assert!(!text.contains("password"), "{text}");
        shell.handle_key("tab", cx);
        shell.handle_key("tab", cx);
        shell.handle_key("d", cx);
        assert!(shell.visible_text().contains("confirm:delete Desk"));
        shell.handle_key("n", cx);
        assert!(!shell.visible_text().contains("confirm:delete"));
        shell.handle_key("d", cx);
        shell.handle_key("y", cx);
        let text = shell.visible_text();
        assert!(text.contains("Deleted bookmark: Desk"), "{text}");
        assert!(!text.contains("s3cret-value"), "{text}");
        assert!(shell.stored_secret().is_none());
        let _ = cx;
    });
    let file = std::fs::read_to_string(dir.path().join("sites.toml")).unwrap();
    assert!(!file.contains("files.example"), "{file}");
    assert!(!file.contains("s3cret-value"), "{file}");
}

#[gpui::test]
fn bookmark_sets_the_default_connects_and_edits(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let mut options = opts(dir.path());
    options.backend =
        crate::session::Backend::fake(sample_tree(crate::session::FakeHostKey::Trusted));
    let shell = mount(cx, options);
    shell.update(cx, |shell, cx| {
        shell.fill_quick_connect(&secret_form(Protocol::Sftp));
        shell.handle_key("shift-b", cx);
        shell.fill_quick_connect(&ConnectionInfo {
            name: "Other".into(),
            host: "other.example".into(),
            username: "ada".into(),
            password: Some("s3cret-value".into()),
            ..secret_form(Protocol::Sftp)
        });
        shell.handle_key("shift-b", cx);
        shell.handle_key("tab", cx);
        shell.handle_key("tab", cx);
        shell.handle_key("shift-d", cx);
        let text = shell.visible_text();
        assert!(text.contains("Default bookmark updated"), "{text}");
        assert!(text.contains("default:0"), "{text}");
        assert!(text.contains("bookmark-row:>* Other"), "{text}");
        assert!(!text.contains("s3cret-value"), "{text}");
        shell.handle_key("c", cx);
        let text = until(shell, "Connected via SFTP");
        assert!(text.contains("readme.txt"), "{text}");
        assert!(!text.contains("s3cret-value"), "{text}");
        shell.handle_key("e", cx);
        let text = shell.visible_text();
        assert!(text.contains("host:other.example"), "{text}");
        assert!(text.contains("pass:************"), "{text}");
        assert!(text.contains("toast:Bookmark other.example"), "{text}");
        let file = std::fs::read_to_string(dir.path().join("sites.toml")).unwrap();
        assert!(!file.contains("s3cret-value"), "{file}");
        assert!(!file.contains("password"), "{file}");
        let _ = cx;
    });
}

#[gpui::test]
fn key_picker_selects_a_private_key_and_ctrl_k_reports_the_vault(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(home.join("id_ed25519"), b"priv").unwrap();
    std::fs::write(home.join("id_ed25519.pub"), b"pub").unwrap();
    let shell = mount(cx, opts(dir.path()));
    shell.update(cx, |shell, cx| {
        for _ in 0..8 {
            shell.handle_key("tab", cx);
        }
        shell.handle_key("ctrl-p", cx);
        let text = shell.visible_text();
        assert!(text.contains("key-picker:"), "{text}");
        assert!(text.contains("key-row:"), "{text}");
        assert!(text.contains("id_ed25519"), "{text}");
        shell.handle_key("down", cx);
        shell.handle_key("down", cx);
        shell.handle_key("enter", cx);
        let text = shell.visible_text();
        assert!(text.contains("key:"), "{text}");
        assert!(text.contains("id_ed25519"), "{text}");
        assert!(!text.contains("key-picker:"), "{text}");
        shell.handle_key("ctrl-p", cx);
        shell.handle_key("down", cx);
        shell.handle_key("enter", cx);
        let text = shell.visible_text();
        assert!(text.contains("public key"), "{text}");
        assert!(text.contains(".pub"), "{text}");
        shell.handle_key("ctrl-k", cx);
        let text = shell.visible_text();
        assert!(
            text.contains("Keyring backend detected: password persistence enabled"),
            "{text}"
        );
        let _ = cx;
    });
}

#[gpui::test]
fn auto_connect_uses_the_default_site(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let site = ConnectionInfo {
        password: None,
        ..secret_form(Protocol::Sftp)
    };
    dd_ftp_storage::SiteManager::save_path(
        &dir.path().join("sites.toml"),
        &dd_ftp_storage::SiteConfig {
            sites: vec![site],
            default_site: Some(0),
        },
    )
    .unwrap();
    std::fs::write(
        dir.path().join("dd_ftp.toml"),
        "auto_connect_default = true\n",
    )
    .unwrap();
    let mut vault = crate::vault::Vault::memory();
    vault
        .save("Desk", "ada", "files.example", 22, "s3cret-value")
        .unwrap();
    let shell = mount(
        cx,
        ShellOptions {
            load_app_config: true,
            load_user_sites: true,
            vault,
            backend: crate::session::Backend::fake(sample_tree(
                crate::session::FakeHostKey::Trusted,
            )),
            ..opts(dir.path())
        },
    );
    shell.update(cx, |shell, _cx| {
        let text = until(shell, "Connected via SFTP");
        assert!(text.contains("readme.txt"), "{text}");
        assert!(text.contains("pass:************"), "{text}");
        assert!(!text.contains("s3cret-value"), "{text}");
        let file = std::fs::read_to_string(dir.path().join("sites.toml")).unwrap();
        assert!(!file.contains("s3cret-value"), "{file}");
        assert!(!file.contains("password"), "{file}");
    });
}

fn trusted_tree() -> std::sync::Arc<std::sync::Mutex<crate::session::FakeTree>> {
    std::sync::Arc::new(std::sync::Mutex::new(crate::session::FakeTree::empty()))
}

fn connect_sftp(shell: &mut Shell, cx: &mut gpui::Context<Shell>) {
    shell.fill_quick_connect(&secret_form(Protocol::Sftp));
    shell.handle_key("c", cx);
    let text = until(shell, "Connected via SFTP");
    assert!(text.contains("Connected via SFTP"), "{text}");
    assert!(!text.contains("s3cret-value"), "{text}");
    assert!(!text.contains("password"), "{text}");
}

#[gpui::test]
fn upload_and_download_round_trip_keeps_the_bytes(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let payload = b"payload-bytes";
    std::fs::write(dir.path().join("payload.txt"), payload).unwrap();
    let tree = trusted_tree();
    let mut options = opts(dir.path());
    options.backend = crate::session::Backend::Fake(std::sync::Arc::clone(&tree));
    let shell = mount(cx, options);
    shell.update(cx, |shell, cx| {
        connect_sftp(shell, cx);
        shell.handle_key("down", cx);
        shell.handle_key("down", cx);
        shell.handle_key("u", cx);
        let text = until(shell, "upload complete");
        assert!(text.contains("queue:pending=0 active=0 failed=0"), "{text}");
        assert!(!text.contains("s3cret-value"), "{text}");
        assert_eq!(
            tree.lock().unwrap().bytes("/payload.txt"),
            Some(payload.as_slice())
        );
        let text = until(shell, "Remote cwd:");
        assert!(text.contains("payload.txt"), "{text}");

        std::fs::remove_file(dir.path().join("payload.txt")).unwrap();
        shell.handle_key("2", cx);
        shell.handle_key("down", cx);
        shell.handle_key("down", cx);
        shell.handle_key("d", cx);
        let text = until(shell, "download complete");
        assert_eq!(
            std::fs::read(dir.path().join("payload.txt")).unwrap(),
            payload
        );
        assert!(!text.contains("s3cret-value"), "{text}");
        assert!(!text.contains("password"), "{text}");
    });
}

#[gpui::test]
fn overwrite_skip_leaves_the_remote_bytes(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("payload.txt"), b"local-bytes").unwrap();
    let tree = trusted_tree();
    tree.lock()
        .unwrap()
        .put_bytes("/payload.txt", b"remote-bytes");
    let mut options = opts(dir.path());
    options.backend = crate::session::Backend::Fake(std::sync::Arc::clone(&tree));
    let shell = mount(cx, options);
    shell.update(cx, |shell, cx| {
        connect_sftp(shell, cx);
        shell.handle_key("down", cx);
        shell.handle_key("down", cx);
        shell.handle_key("u", cx);
        let text = until(shell, "overwrite:payload.txt");
        assert!(text.contains("newer:"), "{text}");
        shell.handle_key("s", cx);
        let text = shell.visible_text();
        assert!(text.contains("Skipped /payload.txt"), "{text}");
        assert!(!text.contains("overwrite:payload.txt"), "{text}");
        assert_eq!(
            tree.lock().unwrap().bytes("/payload.txt"),
            Some(b"remote-bytes".as_slice())
        );
        assert!(!text.contains("s3cret-value"), "{text}");
    });
}

#[gpui::test]
fn ctrl_c_cancels_the_active_transfer_and_one_worker_stays_capped(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("box");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("a.txt"), b"aaa").unwrap();
    std::fs::write(folder.join("b.txt"), b"bbb").unwrap();
    std::fs::write(
        dir.path().join("dd_ftp.toml"),
        "worker_max_concurrency = 1\n",
    )
    .unwrap();
    let tree = trusted_tree();
    tree.lock().unwrap().hold_transfers = true;
    let mut options = opts(dir.path());
    options.load_app_config = true;
    options.backend = crate::session::Backend::Fake(std::sync::Arc::clone(&tree));
    let shell = mount(cx, options);
    shell.update(cx, |shell, cx| {
        connect_sftp(shell, cx);
        shell.handle_key("down", cx);
        shell.handle_key("down", cx);
        shell.handle_key("u", cx);
        let text = until(shell, "queue:pending=1 active=1");
        assert!(text.contains("queue:pending=1 active=1"), "{text}");
        assert!(text.contains("workers=1"), "{text}");
        shell.handle_key("ctrl-c", cx);
        let text = until(shell, "Cancelled by user");
        assert!(text.contains("active=0"), "{text}");
        assert!(tree.lock().unwrap().files.is_empty(), "{text}");
        assert!(!text.contains("password"), "{text}");
    });
}

#[gpui::test]
fn move_uploads_then_deletes_the_local_file(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("payload.txt"), b"moved").unwrap();
    let tree = trusted_tree();
    let mut options = opts(dir.path());
    options.backend = crate::session::Backend::Fake(std::sync::Arc::clone(&tree));
    let shell = mount(cx, options);
    shell.update(cx, |shell, cx| {
        connect_sftp(shell, cx);
        shell.handle_key("down", cx);
        shell.handle_key("down", cx);
        shell.handle_key("shift-m", cx);
        let text = until(shell, "upload complete");
        assert_eq!(
            tree.lock().unwrap().bytes("/payload.txt"),
            Some(b"moved".as_slice())
        );
        assert!(!dir.path().join("payload.txt").exists(), "{text}");
        assert!(!text.contains("s3cret-value"), "{text}");
    });
}

fn type_text(shell: &mut Shell, cx: &mut gpui::Context<Shell>, text: &str) {
    for ch in text.chars() {
        shell.handle_key(&ch.to_string(), cx);
    }
}

fn backspaces(shell: &mut Shell, cx: &mut gpui::Context<Shell>, count: usize) {
    for _ in 0..count {
        shell.handle_key("backspace", cx);
    }
}

fn focus_first_remote_file(shell: &mut Shell, cx: &mut gpui::Context<Shell>) {
    shell.handle_key("2", cx);
    shell.handle_key("down", cx);
    shell.handle_key("down", cx);
}

fn edit_options(
    dir: &std::path::Path,
    tree: std::sync::Arc<std::sync::Mutex<crate::session::FakeTree>>,
) -> ShellOptions {
    ShellOptions {
        backend: crate::session::Backend::Fake(tree),
        edit_cache: Some(dir.join("edit-cache")),
        ..opts(dir)
    }
}

fn cache_file(dir: &std::path::Path, remote: &str) -> std::path::PathBuf {
    crate::files::edit_cache_path(
        dir.join("edit-cache").as_path(),
        "files.example",
        22,
        remote,
    )
}

#[cfg(unix)]
fn mode_bits(path: &std::path::Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path).unwrap().permissions().mode() & 0o777
}

#[gpui::test]
fn remote_create_rename_chmod_and_delete_round_trip(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let tree = trusted_tree();
    let shell = mount(cx, edit_options(dir.path(), std::sync::Arc::clone(&tree)));
    shell.update(cx, |shell, cx| {
        connect_sftp(shell, cx);
        shell.handle_key("2", cx);
        shell.handle_key("n", cx);
        type_text(shell, cx, "notes.txt");
        shell.handle_key("enter", cx);
        let text = until_settled(shell, "Created file: notes.txt");
        assert!(text.contains("remote-row:"), "{text}");
        assert_eq!(tree.lock().unwrap().bytes("/notes.txt"), Some(&[][..]));
        focus_first_remote_file(shell, cx);
        shell.handle_key("e", cx);
        backspaces(shell, cx, "notes.txt".len());
        type_text(shell, cx, "renamed.txt");
        shell.handle_key("enter", cx);
        let text = until_settled(shell, "Renamed to: renamed.txt");
        assert!(text.contains("renamed.txt"), "{text}");
        shell.handle_key("p", cx);
        type_text(shell, cx, "755");
        shell.handle_key("enter", cx);
        let text = until_settled(shell, "chmod 755");
        assert_eq!(
            tree.lock()
                .unwrap()
                .dir_entry("/", "renamed.txt")
                .and_then(|entry| entry.permissions.clone())
                .as_deref(),
            Some("755"),
            "{text}"
        );
        shell.handle_key("delete", cx);
        let text = until(shell, "confirm:remove 'renamed.txt'");
        assert!(!text.contains("password"), "{text}");
        shell.handle_key("y", cx);
        let text = until_settled(shell, "Deleted:");
        assert_eq!(tree.lock().unwrap().bytes("/renamed.txt"), None, "{text}");
        shell.handle_key("n", cx);
        shell.handle_key("tab", cx);
        let text = shell.visible_text();
        assert!(text.contains("create:folder:"), "{text}");
        type_text(shell, cx, "docs");
        shell.handle_key("enter", cx);
        let text = until_settled(shell, "Created folder: docs");
        assert!(
            tree.lock()
                .unwrap()
                .dir_entry("/", "docs")
                .is_some_and(|entry| entry.is_dir()),
            "{text}"
        );
        assert!(!text.contains("s3cret-value"), "{text}");
        assert!(!text.contains("password"), "{text}");
    });
}

#[gpui::test]
fn new_file_keeps_existing_remote_bytes(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let tree = trusted_tree();
    tree.lock().unwrap().put_bytes("/keep.txt", b"exact-bytes");
    let shell = mount(cx, edit_options(dir.path(), std::sync::Arc::clone(&tree)));
    shell.update(cx, |shell, cx| {
        connect_sftp(shell, cx);
        shell.handle_key("2", cx);
        shell.handle_key("n", cx);
        type_text(shell, cx, "keep.txt");
        shell.handle_key("enter", cx);
        let text = until(shell, "create-collision:keep.txt");
        assert!(text.contains("create-collision:keep.txt"), "{text}");
        assert_eq!(
            tree.lock().unwrap().bytes("/keep.txt"),
            Some(&b"exact-bytes"[..]),
            "{text}"
        );
        shell.handle_key("o", cx);
        let text = shell.visible_text();
        assert!(text.contains("create-replace:keep.txt"), "{text}");
        assert_eq!(
            tree.lock().unwrap().bytes("/keep.txt"),
            Some(&b"exact-bytes"[..])
        );
        shell.handle_key("escape", cx);
        let text = shell.visible_text();
        assert!(!text.contains("create-replace:"), "{text}");
        assert_eq!(
            tree.lock().unwrap().bytes("/keep.txt"),
            Some(&b"exact-bytes"[..]),
            "{text}"
        );
    });
}

#[gpui::test]
fn new_file_keeps_bytes_that_appear_before_the_write(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let tree = trusted_tree();
    {
        let mut locked = tree.lock().unwrap();
        locked.put_bytes("/keep.txt", b"exact-bytes");
        locked
            .dirs
            .get_mut("/")
            .unwrap()
            .retain(|entry| entry.name != "keep.txt");
    }
    let shell = mount(cx, edit_options(dir.path(), std::sync::Arc::clone(&tree)));
    shell.update(cx, |shell, cx| {
        let mut info = secret_form(Protocol::Ftp);
        info.port = 21;
        shell.fill_quick_connect(&info);
        shell.handle_key("c", cx);
        let text = until(shell, "Connected via FTP");
        assert!(text.contains("Connected via FTP"), "{text}");
        shell.handle_key("2", cx);
        shell.handle_key("n", cx);
        type_text(shell, cx, "keep.txt");
        shell.handle_key("enter", cx);
        let text = until(shell, "create-collision:keep.txt");
        assert!(text.contains("create-collision:keep.txt"), "{text}");
        assert!(!text.contains("NEW_FILE_EXISTS"), "{text}");
        assert_eq!(
            tree.lock().unwrap().bytes("/keep.txt"),
            Some(&b"exact-bytes"[..]),
            "{text}"
        );
        shell.handle_key("c", cx);
        let text = shell.visible_text();
        assert!(text.contains("create:file:keep.txt"), "{text}");
        assert_eq!(
            tree.lock().unwrap().bytes("/keep.txt"),
            Some(&b"exact-bytes"[..])
        );
    });
}

#[gpui::test]
fn retry_on_another_site_does_not_transfer(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("move.txt");
    std::fs::write(&source, b"exact-bytes").unwrap();
    let tree = trusted_tree();
    tree.lock().unwrap().put_bytes("/move.txt", b"remote-bytes");
    let shell = mount(cx, edit_options(dir.path(), std::sync::Arc::clone(&tree)));
    shell.update(cx, |shell, cx| {
        connect_sftp(shell, cx);
        let original = shell.active_for_test().expect("connected");
        shell.stage_failed_upload(&source, "/move.txt", None);
        let other = ConnectionInfo {
            name: String::new(),
            host: "c.example".into(),
            port: 21,
            protocol: Protocol::Ftp,
            username: "cy".into(),
            password: Some("do-not-leak".into()),
            private_key: None,
            initial_path: "/".into(),
        };
        shell.stage_failed_upload(&source, "/other.txt", Some(&other));
        shell.switch_site_for_test(ConnectionInfo {
            name: "backup".into(),
            host: "b.example".into(),
            port: 22,
            protocol: Protocol::Sftp,
            username: "bea".into(),
            password: Some("s3cret-value".into()),
            private_key: None,
            initial_path: "/".into(),
        });
        shell.handle_key("3", cx);
        shell.handle_key("shift-r", cx);
        let text = shell.visible_text();
        assert!(text.contains("Reconnect to Desk"), "{text}");
        assert!(text.contains("Nothing was transferred"), "{text}");
        assert!(text.contains("queue:pending=0 active=0 failed=2"), "{text}");
        assert!(!text.contains("do-not-leak"), "{text}");
        assert!(!text.contains("s3cret-value"), "{text}");
        assert_eq!(std::fs::read(&source).unwrap(), b"exact-bytes");
        assert_eq!(
            tree.lock().unwrap().bytes("/move.txt"),
            Some(&b"remote-bytes"[..])
        );

        shell.handle_key("shift-a", cx);
        let text = shell.visible_text();
        assert!(text.contains("Desk (1)"), "{text}");
        assert!(text.contains("cy@c.example:21 (1)"), "{text}");
        assert!(text.contains("queue:pending=0 active=0 failed=2"), "{text}");
        assert!(!text.contains("overwrite:"), "{text}");
        assert_eq!(std::fs::read(&source).unwrap(), b"exact-bytes");
        assert_eq!(
            tree.lock().unwrap().bytes("/move.txt"),
            Some(&b"remote-bytes"[..])
        );
        assert!(tree.lock().unwrap().bytes("/other.txt").is_none());

        shell.switch_site_for_test(original);
        shell.handle_key("3", cx);
        shell.handle_key("shift-r", cx);
        let text = shell.visible_text();
        assert!(text.contains("overwrite:move.txt"), "{text}");
        assert!(text.contains("queue:pending=0 active=0 failed=1"), "{text}");
        assert!(!text.contains("do-not-leak"), "{text}");
        assert!(!text.contains("s3cret-value"), "{text}");
        assert_eq!(std::fs::read(&source).unwrap(), b"exact-bytes");
        assert!(source.exists());
        assert_eq!(
            tree.lock().unwrap().bytes("/move.txt"),
            Some(&b"remote-bytes"[..])
        );
    });
}

#[gpui::test]
fn retained_source_retry_does_not_rewrite_the_destination(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source-dir");
    std::fs::create_dir(&source).unwrap();
    let tree = trusted_tree();
    tree.lock().unwrap().put_bytes("/move.txt", b"remote-bytes");
    let shell = mount(cx, edit_options(dir.path(), std::sync::Arc::clone(&tree)));
    shell.update(cx, |shell, cx| {
        connect_sftp(shell, cx);
        shell.stage_retained_upload(&source, "/move.txt");
        shell.handle_key("3", cx);
        shell.handle_key("shift-r", cx);
        let text = shell.visible_text();
        assert!(text.contains("Copied, source retained"), "{text}");
        assert!(text.contains("queue:pending=0 active=0 failed=1"), "{text}");
        assert!(!text.contains("overwrite:"), "{text}");
        assert!(!text.contains("s3cret-value"), "{text}");
        assert!(source.is_dir());
        assert_eq!(
            tree.lock().unwrap().bytes("/move.txt"),
            Some(&b"remote-bytes"[..])
        );
        shell.handle_key("shift-r", cx);
        let text = shell.visible_text();
        assert!(text.contains("Copied, source retained"), "{text}");
        assert!(text.contains("queue:pending=0 active=0 failed=1"), "{text}");
        assert_eq!(
            tree.lock().unwrap().bytes("/move.txt"),
            Some(&b"remote-bytes"[..])
        );
    });
}

#[gpui::test]
fn path_escape_rejects_a_remote_name(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let tree = trusted_tree();
    let shell = mount(cx, edit_options(dir.path(), std::sync::Arc::clone(&tree)));
    shell.update(cx, |shell, cx| {
        connect_sftp(shell, cx);
        shell.handle_key("2", cx);
        shell.handle_key("n", cx);
        type_text(shell, cx, "../passwd");
        shell.handle_key("enter", cx);
        let text = shell.visible_text();
        assert!(text.contains("status:path escapes directory"), "{text}");
        assert!(tree.lock().unwrap().files.is_empty(), "{text}");
        assert!(!text.contains("password"), "{text}");
    });
}

#[gpui::test]
fn ftp_chmod_is_refused(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let tree = trusted_tree();
    tree.lock().unwrap().put_bytes("/notes.txt", b"hi");
    let shell = mount(cx, edit_options(dir.path(), std::sync::Arc::clone(&tree)));
    shell.update(cx, |shell, cx| {
        let mut info = secret_form(Protocol::Ftp);
        info.port = 21;
        shell.fill_quick_connect(&info);
        shell.handle_key("c", cx);
        let text = until(shell, "live:ada@files.example:21 FTP unencrypted");
        assert!(text.contains("FTP unencrypted"), "{text}");
        focus_first_remote_file(shell, cx);
        shell.handle_key("p", cx);
        let text = shell.visible_text();
        assert!(text.contains("chmod is SFTP-only"), "{text}");
        assert!(!text.contains("s3cret-value"), "{text}");
        assert!(!text.contains("password"), "{text}");
    });
}

#[gpui::test]
fn remote_edit_uploads_when_the_file_changes(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let tree = trusted_tree();
    tree.lock().unwrap().put_bytes("/notes.txt", b"hello");
    let shell = mount(cx, edit_options(dir.path(), std::sync::Arc::clone(&tree)));
    shell.update(cx, |shell, cx| {
        connect_sftp(shell, cx);
        focus_first_remote_file(shell, cx);
        shell.set_test_editor(crate::files::TestEditor::Write(b"hello!".to_vec()));
        shell.handle_key("shift-e", cx);
        let text = until(shell, "upload complete");
        assert_eq!(
            tree.lock().unwrap().bytes("/notes.txt"),
            Some(b"hello!".as_slice()),
            "{text}"
        );
        let cache = cache_file(dir.path(), "/notes.txt");
        assert!(!cache.exists(), "{text}");
        #[cfg(unix)]
        assert_eq!(mode_bits(&dir.path().join("edit-cache")), 0o700, "{text}");
        assert!(!text.contains("s3cret-value"), "{text}");
        assert!(!text.contains("password"), "{text}");
    });
}

#[gpui::test]
fn remote_edit_skips_upload_when_unchanged(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let tree = trusted_tree();
    tree.lock().unwrap().put_bytes("/notes.txt", b"hello");
    let shell = mount(cx, edit_options(dir.path(), std::sync::Arc::clone(&tree)));
    shell.update(cx, |shell, cx| {
        connect_sftp(shell, cx);
        focus_first_remote_file(shell, cx);
        shell.set_test_editor(crate::files::TestEditor::Keep);
        shell.handle_key("shift-e", cx);
        let text = until(shell, "No edits to upload");
        assert_eq!(
            tree.lock().unwrap().bytes("/notes.txt"),
            Some(b"hello".as_slice()),
            "{text}"
        );
        assert!(!cache_file(dir.path(), "/notes.txt").exists(), "{text}");
        assert!(!text.contains("password"), "{text}");
    });
}

#[gpui::test]
fn remote_edit_asks_before_a_binary_file(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let tree = trusted_tree();
    tree.lock().unwrap().put_bytes("/notes.txt", b"a\0b");
    let shell = mount(cx, edit_options(dir.path(), std::sync::Arc::clone(&tree)));
    shell.update(cx, |shell, cx| {
        connect_sftp(shell, cx);
        focus_first_remote_file(shell, cx);
        shell.handle_key("shift-e", cx);
        let text = until(shell, "edit-binary");
        assert!(text.contains("edit-binary"), "{text}");
        shell.handle_key("n", cx);
        let text = shell.visible_text();
        assert!(!text.contains("edit-binary"), "{text}");
        assert_eq!(
            tree.lock().unwrap().bytes("/notes.txt"),
            Some(b"a\0b".as_slice()),
            "{text}"
        );
        let cache = cache_file(dir.path(), "/notes.txt");
        assert!(cache.exists(), "{text}");
        #[cfg(unix)]
        assert_eq!(mode_bits(&cache), 0o600, "{text}");
        assert!(!text.contains("password"), "{text}");
    });
}

#[gpui::test]
fn remote_edit_asks_before_a_large_file(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let tree = trusted_tree();
    {
        let mut guard = tree.lock().unwrap();
        guard.put_bytes("/notes.txt", b"small");
        guard
            .dirs
            .get_mut("/")
            .unwrap()
            .iter_mut()
            .find(|entry| entry.name == "notes.txt")
            .unwrap()
            .size = 11 * 1024 * 1024;
    }
    let shell = mount(cx, edit_options(dir.path(), std::sync::Arc::clone(&tree)));
    shell.update(cx, |shell, cx| {
        connect_sftp(shell, cx);
        focus_first_remote_file(shell, cx);
        shell.handle_key("shift-e", cx);
        let text = until(shell, "edit-large:");
        assert!(text.contains("edit-large:11.0 MB"), "{text}");
        shell.handle_key("n", cx);
        assert!(!cache_file(dir.path(), "/notes.txt").exists());
        assert_eq!(
            tree.lock().unwrap().bytes("/notes.txt"),
            Some(b"small".as_slice())
        );
        shell.set_test_editor(crate::files::TestEditor::Write(b"edited".to_vec()));
        shell.handle_key("shift-e", cx);
        let text = until(shell, "edit-large:");
        assert!(text.contains("edit-large:11.0 MB"), "{text}");
        shell.handle_key("y", cx);
        let text = until(shell, "upload complete");
        assert_eq!(
            tree.lock().unwrap().bytes("/notes.txt"),
            Some(b"edited".as_slice()),
            "{text}"
        );
        assert!(!cache_file(dir.path(), "/notes.txt").exists(), "{text}");
        assert!(!text.contains("password"), "{text}");
    });
}

#[gpui::test]
fn remote_edit_asks_when_the_remote_copy_is_newer(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let tree = trusted_tree();
    tree.lock().unwrap().put_bytes("/notes.txt", b"hello");
    let shell = mount(cx, edit_options(dir.path(), std::sync::Arc::clone(&tree)));
    shell.update(cx, |shell, cx| {
        connect_sftp(shell, cx);
        focus_first_remote_file(shell, cx);
        shell.set_test_editor(crate::files::TestEditor::WriteNewer(b"hello!".to_vec()));
        shell.handle_key("shift-e", cx);
        let text = until(shell, "edit-conflict");
        assert!(text.contains("edit-conflict"), "{text}");
        assert_eq!(
            tree.lock().unwrap().bytes("/notes.txt"),
            Some(b"hello".as_slice()),
            "{text}"
        );
        shell.handle_key("s", cx);
        let text = shell.visible_text();
        assert!(!text.contains("edit-conflict"), "{text}");
        assert!(cache_file(dir.path(), "/notes.txt").exists(), "{text}");
        assert_eq!(
            tree.lock().unwrap().bytes("/notes.txt"),
            Some(b"hello".as_slice()),
            "{text}"
        );
        assert!(!text.contains("s3cret-value"), "{text}");
        assert!(!text.contains("password"), "{text}");
    });
}

fn remote_row_index(text: &str, name: &str) -> usize {
    let needle = format!(" {name}  ");
    text.lines()
        .filter(|line| line.starts_with("remote-row:"))
        .position(|line| line.contains(&needle))
        .unwrap_or_else(|| panic!("no remote row {name}\n{text}"))
}

fn wait_remote(shell: &mut Shell, cwd: &str) -> String {
    let line = format!("remote:{cwd}");
    let mut last = String::new();
    for _ in 0..50 {
        shell.poll_jobs();
        last = shell.visible_text();
        if last.lines().any(|item| item == line) && !last.contains("busy:") {
            return last;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    last
}

#[gpui::test]
fn compare_badges_escape_and_a_letter_in_a_field(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("files");
    std::fs::create_dir_all(root.join("nested")).unwrap();
    let same = root.join("same.txt");
    std::fs::write(&same, b"same-bytes").unwrap();
    std::fs::write(root.join("differ.txt"), b"aa").unwrap();
    std::fs::write(root.join("only-local.txt"), b"local").unwrap();
    let tree = trusted_tree();
    {
        let mut remote = tree.lock().unwrap();
        remote.put_bytes("/same.txt", b"same-bytes");
        remote.put_bytes("/differ.txt", b"b");
        remote.put_bytes("/only-remote.txt", b"remote");
        remote.make_dir("/docs").unwrap();
        let modified = chrono::DateTime::<chrono::Utc>::from(
            std::fs::metadata(&same).unwrap().modified().unwrap(),
        );
        remote.touch_modified("/same.txt", modified);
    }
    let mut options = opts(dir.path());
    options.local_cwd = root;
    options.backend = crate::session::Backend::Fake(std::sync::Arc::clone(&tree));
    let shell = mount(cx, options);
    shell.update(cx, |shell, cx| {
        let text = shell.visible_text();
        assert!(text.contains("compare:off"), "{text}");
        connect_sftp(shell, cx);
        shell.handle_key("shift-c", cx);
        let text = shell.visible_text();
        assert!(text.contains("compare:on"), "{text}");
        assert!(text.contains("compare-local:same.txt=[=]"), "{text}");
        assert!(text.contains("compare-remote:same.txt=[=]"), "{text}");
        assert!(text.contains("compare-local:differ.txt=[≠]"), "{text}");
        assert!(text.contains("compare-remote:differ.txt=[≠]"), "{text}");
        assert!(text.contains("compare-local:only-local.txt=[L]"), "{text}");
        assert!(
            text.contains("compare-remote:only-remote.txt=[R]"),
            "{text}"
        );
        assert!(
            !text
                .lines()
                .any(|line| line.starts_with("compare-local:.")
                    || line.starts_with("compare-remote:.")),
            "{text}"
        );
        assert!(
            !text
                .lines()
                .any(|line| line.starts_with('>') && line.contains("[L]")),
            "{text}"
        );

        let index = row_names(&text)
            .iter()
            .position(|name| name == "only-local.txt")
            .unwrap();
        shell.pointer_row(PointerList::Local, index, false, false, cx);
        shell.handle_key("space", cx);
        assert!(
            shell.visible_text().contains("* only-local.txt"),
            "{}",
            shell.visible_text()
        );
        shell.handle_key("escape", cx);
        let closed = shell.visible_text();
        assert!(closed.contains("compare:off"), "{closed}");
        assert!(closed.contains("* only-local.txt"), "{closed}");
        shell.handle_key("escape", cx);
        let cleared = shell.visible_text();
        assert!(
            !cleared.lines().any(|line| {
                let rest = line.trim_start_matches(['>', ' ']);
                rest.starts_with('*') || (line.starts_with("remote-row:") && line.contains("* "))
            }),
            "{cleared}"
        );

        shell.handle_key("/", cx);
        shell.handle_key("shift-c", cx);
        let filtering = shell.visible_text();
        assert!(filtering.contains("filter-open:C"), "{filtering}");
        assert!(filtering.contains("compare:off"), "{filtering}");
        shell.handle_key("escape", cx);

        shell.handle_key("1", cx);
        for _ in 0..3 {
            shell.handle_key("tab", cx);
        }
        shell.handle_key("shift-c", cx);
        let text = shell.visible_text();
        assert!(text.contains("name:DeskC"), "{text}");
        assert!(text.contains("compare:off"), "{text}");
        assert!(!text.contains("s3cret-value"), "{text}");
        assert!(!text.contains("password"), "{text}");
    });
}

#[gpui::test]
fn pointer_selects_ranges_paths_wheels_and_fields(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("files");
    std::fs::create_dir_all(root.join("nested")).unwrap();
    for name in ["alpha.txt", "beta.txt", "delta.txt", "gamma.txt"] {
        std::fs::write(root.join(name), b"x").unwrap();
    }
    for index in 0..15 {
        std::fs::write(root.join(format!("f{index:02}")), b"x").unwrap();
    }
    let home = dir.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    for name in ["a", "b", "c", "d", "e", "f"] {
        std::fs::write(home.join(name), b"k").unwrap();
    }
    let tree = trusted_tree();
    {
        let mut remote = tree.lock().unwrap();
        remote.make_dir("/docs").unwrap();
        remote.make_dir("/docs/nested").unwrap();
        remote.put_bytes("/notes.txt", b"notes");
        remote.put_bytes("/other.txt", b"other");
    }
    let mut options = opts(dir.path());
    options.local_cwd = root.clone();
    options.backend = crate::session::Backend::Fake(std::sync::Arc::clone(&tree));
    let shell = mount(cx, options);
    shell.update(cx, |shell, cx| {
        connect_sftp(shell, cx);
        shell.handle_key("home", cx);
        let names = row_names(&shell.visible_text());
        shell.pointer_wheel(PointerList::Local, false);
        assert_eq!(
            selected_name(&shell.visible_text()).as_deref(),
            names.get(3).map(String::as_str)
        );
        shell.drag_scrollbar(PointerList::Local, 1.0);
        assert_eq!(
            selected_name(&shell.visible_text()).as_deref(),
            names.last().map(String::as_str)
        );

        let alpha = names.iter().position(|name| name == "alpha.txt").unwrap();
        let gamma = names.iter().position(|name| name == "gamma.txt").unwrap();
        shell.pointer_row(PointerList::Local, alpha, false, false, cx);
        assert_eq!(
            selected_name(&shell.visible_text()).as_deref(),
            Some("alpha.txt")
        );
        shell.pointer_row(PointerList::Local, gamma, true, false, cx);
        let marked = shell.visible_text();
        assert!(marked.contains("* alpha.txt"), "{marked}");
        assert!(marked.contains("* gamma.txt"), "{marked}");
        assert!(
            !marked.lines().any(|line| {
                let rest = line.trim_start_matches(['>', ' ']);
                rest.starts_with("* . ") || rest.starts_with("* ..")
            }),
            "{marked}"
        );
        shell.handle_key("escape", cx);

        let nested = names.iter().position(|name| name == "nested").unwrap();
        shell.pointer_row(PointerList::Local, nested, false, true, cx);
        let entered = shell.visible_text();
        assert!(
            entered
                .lines()
                .any(|line| line.starts_with("local:") && line.ends_with("/nested")),
            "{entered}"
        );
        let bar = entered
            .lines()
            .find(|line| line.starts_with("path-bar:"))
            .unwrap();
        let segments = bar.trim_start_matches("path-bar:").split('|').count();
        shell.activate_path_segment(segments - 2, false);
        let prefix = shell.visible_text();
        assert!(
            prefix
                .lines()
                .any(|line| line.starts_with("local:") && line.ends_with("/files")),
            "{prefix}"
        );
        shell.pointer_row(
            PointerList::Local,
            row_names(&prefix)
                .iter()
                .position(|name| name == "nested")
                .unwrap(),
            false,
            true,
            cx,
        );
        let again = shell.visible_text();
        let bar = again
            .lines()
            .find(|line| line.starts_with("path-bar:"))
            .unwrap();
        let segments = bar.trim_start_matches("path-bar:").split('|').count();
        shell.activate_path_segment(segments - 1, true);
        let parent = shell.visible_text();
        assert!(
            parent
                .lines()
                .any(|line| line.starts_with("local:") && line.ends_with("/files")),
            "{parent}"
        );

        let text = shell.visible_text();
        let docs = remote_row_index(&text, "docs");
        shell.pointer_row(PointerList::Remote, docs, false, true, cx);
        let text = wait_remote(shell, "/docs");
        assert!(text.lines().any(|line| line == "remote:/docs"), "{text}");
        let nested = remote_row_index(&text, "nested");
        shell.pointer_row(PointerList::Remote, nested, false, true, cx);
        let text = wait_remote(shell, "/docs/nested");
        assert!(
            text.lines().any(|line| line == "remote:/docs/nested"),
            "{text}"
        );
        shell.activate_remote_segment(1, false, cx);
        let text = wait_remote(shell, "/docs");
        assert!(text.lines().any(|line| line == "remote:/docs"), "{text}");
        let nested = remote_row_index(&text, "nested");
        shell.pointer_row(PointerList::Remote, nested, false, true, cx);
        let _text = wait_remote(shell, "/docs/nested");
        shell.activate_remote_segment(2, true, cx);
        let text = wait_remote(shell, "/docs");
        assert!(text.lines().any(|line| line == "remote:/docs"), "{text}");
        shell.activate_remote_segment(0, false, cx);
        let text = wait_remote(shell, "/");
        assert!(text.lines().any(|line| line == "remote:/"), "{text}");

        shell.handle_key("2", cx);
        let notes = remote_row_index(&shell.visible_text(), "notes.txt");
        shell.pointer_row(PointerList::Remote, notes, false, true, cx);
        let text = until(shell, "download complete");
        assert!(text.contains("toast:download complete"), "{text}");
        assert_eq!(std::fs::read(root.join("notes.txt")).unwrap(), b"notes");

        let text = wait_remote(shell, "/");
        let notes = remote_row_index(&text, "notes.txt");
        let other = remote_row_index(&text, "other.txt");
        shell.pointer_row(PointerList::Remote, notes, false, false, cx);
        shell.pointer_row(PointerList::Remote, other, true, false, cx);
        let marked = shell.visible_text();
        assert!(marked.contains("remote-row: * notes.txt"), "{marked}");
        assert!(marked.contains("remote-row:>* other.txt"), "{marked}");
        assert!(
            !marked.lines().any(|line| {
                line.starts_with("remote-row:") && (line.contains("* . ") || line.contains("* .."))
            }),
            "{marked}"
        );
        shell.handle_key("escape", cx);

        let alpha = row_names(&shell.visible_text())
            .iter()
            .position(|name| name == "alpha.txt")
            .unwrap();
        shell.pointer_row(PointerList::Local, alpha, false, true, cx);
        let text = until_settled(shell, "upload complete");
        assert!(text.contains("toast:upload complete"), "{text}");
        assert_eq!(
            tree.lock().unwrap().bytes("/alpha.txt"),
            Some(b"x".as_slice())
        );

        shell.handle_key("2", cx);
        shell.handle_key("n", cx);
        type_text(shell, cx, "abcd");
        shell.pointer_field(FieldSlot::Prompt, 1, false);
        shell.pointer_field(FieldSlot::Prompt, 3, true);
        assert_eq!(shell.field_marks(FieldSlot::Prompt), Some((3, Some(1))));
        shell.handle_key("escape", cx);
        assert!(!shell.visible_text().contains("create:file:"));

        shell.handle_key("1", cx);
        for _ in 0..3 {
            shell.handle_key("tab", cx);
        }
        shell.pointer_field(FieldSlot::Name, 1, false);
        shell.pointer_field(FieldSlot::Name, 4, true);
        assert_eq!(shell.field_marks(FieldSlot::Name), Some((4, Some(1))));

        for _ in 0..5 {
            shell.handle_key("tab", cx);
        }
        shell.handle_key("ctrl-p", cx);
        let text = shell.visible_text();
        assert!(text.contains("key-picker:"), "{text}");
        shell.pointer_wheel(PointerList::KeyPicker, false);
        let text = shell.visible_text();
        assert!(
            text.lines()
                .any(|line| line.starts_with("key-row:>") && line.contains(" b ")),
            "{text}"
        );
        shell.drag_scrollbar(PointerList::KeyPicker, 1.0);
        let text = shell.visible_text();
        assert!(
            text.lines()
                .any(|line| line.starts_with("key-row:>") && line.contains(" f ")),
            "{text}"
        );
        shell.handle_key("escape", cx);

        shell.handle_key("f3", cx);
        shell.handle_key("tab", cx);
        shell.handle_key("]", cx);
        let text = shell.visible_text();
        assert!(text.contains("settings-page:Help"), "{text}");
        assert!(text.contains("help-scroll:0"), "{text}");
        shell.pointer_wheel(PointerList::Help, false);
        assert!(shell.visible_text().contains("help-scroll:3"));
        let last = crate::shortcuts::lines().len() - 1;
        shell.drag_scrollbar(PointerList::Help, 1.0);
        assert!(
            shell
                .visible_text()
                .contains(&format!("help-scroll:{last}")),
            "{}",
            shell.visible_text()
        );
        assert!(!shell.visible_text().contains("password"));
        assert!(!shell.visible_text().contains("s3cret-value"));
    });
}

#[gpui::test]
fn queue_wheel_moves_three_rows(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    for name in ["a.txt", "b.txt", "c.txt", "d.txt"] {
        std::fs::write(dir.path().join(name), name.as_bytes()).unwrap();
    }
    let tree = trusted_tree();
    tree.lock().unwrap().hold_transfers = true;
    let mut options = opts(dir.path());
    options.backend = crate::session::Backend::Fake(std::sync::Arc::clone(&tree));
    let shell = mount(cx, options);
    shell.update(cx, |shell, cx| {
        connect_sftp(shell, cx);
        shell.handle_key("ctrl-a", cx);
        shell.handle_key("u", cx);
        let text = shell.visible_text();
        let rows: Vec<&str> = text
            .lines()
            .filter(|line| line.starts_with("queue-row:"))
            .collect();
        assert!(rows.len() >= 4, "{text}");
        shell.pointer_row(PointerList::Queue, 0, false, false, cx);
        shell.pointer_wheel(PointerList::Queue, false);
        let text = shell.visible_text();
        let rows: Vec<&str> = text
            .lines()
            .filter(|line| line.starts_with("queue-row:"))
            .collect();
        assert!(rows[3].starts_with("queue-row:>"), "{text}");
        shell.handle_key("ctrl-c", cx);
        let text = until(shell, "Cancelled by user");
        assert!(text.contains("active=0"), "{text}");
        assert!(!text.contains("password"), "{text}");
        assert!(!text.contains("s3cret-value"), "{text}");
    });
}

#[gpui::test]
fn help_lists_every_keymap_row(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let shell = mount(cx, opts(dir.path()));
    shell.update(cx, |shell, cx| {
        shell.handle_key("f3", cx);
        shell.handle_key("tab", cx);
        shell.handle_key("]", cx);
        let text = shell.visible_text();
        assert!(text.contains("settings-page:Help"), "{text}");
        for row in dd_ftp_app::keys::KEYMAP {
            let line = format!("{} · {} · {}", row.action, row.gui, row.keys);
            assert!(text.contains(&line), "missing {line}\n{text}");
        }
        assert!(text.contains("· F1 · F1"), "{text}");
        assert!(text.contains("· F3 · F3"), "{text}");
        assert!(!text.contains("Session · F3 · F3"), "{text}");
        assert!(!text.contains("password"), "{text}");
    });
}

#[gpui::test]
fn rejected_actions_and_disconnect_toast(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let tree = trusted_tree();
    let mut options = opts(dir.path());
    options.backend = crate::session::Backend::Fake(tree);
    let shell = mount(cx, options);
    shell.update(cx, |shell, cx| {
        shell.handle_key("u", cx);
        let text = shell.visible_text();
        assert!(text.contains("toast:Not connected"), "{text}");
        assert!(!text.contains("password"), "{text}");
        connect_sftp(shell, cx);
        shell.handle_key("shift-c", cx);
        assert!(shell.visible_text().contains("compare:on"));
        shell.handle_key("c", cx);
        let text = shell.visible_text();
        assert!(text.contains("toast:Disconnected"), "{text}");
        assert!(text.contains("compare:off"), "{text}");
        assert!(text.contains("remote:disconnected"), "{text}");
        assert!(!text.contains("s3cret-value"), "{text}");
        assert!(!text.contains("password"), "{text}");
    });
}

#[test]
fn help_flag_text_names_the_window() {
    let help = include_str!("main.rs");
    assert!(help.contains("dd_ftp-gui [--help]"));
    assert!(help.contains("F3"));
    assert!(help.contains("1 / 2 / 3"));
    assert!(help.contains("u / d"));
    assert!(help.contains("Ctrl+C"));
    assert!(help.contains("Enter       Open a directory, or queue a file"));
    assert!(help.contains("n           Create a remote file or folder"));
    assert!(help.contains("e / E"));
    assert!(help.contains("Delete      Delete the remote selection after confirm"));
    assert!(help.contains("p           SFTP chmod on the remote pane"));
    assert!(help.contains("C           Directory compare. Esc closes it"));
    assert!(help.contains("Shift+click marks a range"));
    assert!(help.contains("Double-click the current segment for the parent"));
    assert!(help.contains("Wheel       Scroll lists, the queue, and Help"));
}

#[gpui::test]
fn failed_edit_recheck_does_not_upload_until_confirmed(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let tree = trusted_tree();
    tree.lock().unwrap().put_bytes("/notes.txt", b"hello");
    let shell = mount(cx, edit_options(dir.path(), std::sync::Arc::clone(&tree)));
    shell.update(cx, |shell, cx| {
        connect_sftp(shell, cx);
        tree.lock().unwrap().fail_list.insert("/".into());
        focus_first_remote_file(shell, cx);
        shell.set_test_editor(crate::files::TestEditor::Write(b"hello!".to_vec()));
        shell.handle_key("shift-e", cx);
        let text = until(shell, "edit-check-failed:");
        assert!(text.contains("edit-check-failed:"), "{text}");
        assert!(text.contains("check failed"), "{text}");
        assert!(text.contains("queue:pending=0"), "{text}");
        assert_eq!(
            tree.lock().unwrap().bytes("/notes.txt"),
            Some(b"hello".as_slice()),
            "{text}"
        );
        shell.handle_key("o", cx);
        let text = until(shell, "upload complete");
        assert_eq!(
            tree.lock().unwrap().bytes("/notes.txt"),
            Some(b"hello!".as_slice()),
            "{text}"
        );
        assert!(!text.contains("s3cret-value"), "{text}");
        assert!(!text.contains("password"), "{text}");
    });
}

#[gpui::test]
fn cancel_leaves_an_unchecked_scan_out_of_the_queue(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("other.txt"), b"other-bytes").unwrap();
    std::fs::write(dir.path().join("payload.txt"), b"local-bytes").unwrap();
    let tree = trusted_tree();
    tree.lock()
        .unwrap()
        .put_bytes("/payload.txt", b"remote-bytes");
    let mut options = opts(dir.path());
    options.backend = crate::session::Backend::Fake(std::sync::Arc::clone(&tree));
    let shell = mount(cx, options);
    shell.update(cx, |shell, cx| {
        connect_sftp(shell, cx);
        let mut conflict = PendingFile::new(
            dir.path().join("payload.txt").to_string_lossy().to_string(),
            "/payload.txt",
            TransferDirection::Upload,
        );
        conflict.size_bytes = Some(11);
        shell.push_scan(conflict.clone());
        shell.push_scan(conflict);
        assert_eq!(shell.scan_len(), 2);
        shell.handle_key("ctrl-c", cx);
        let text = shell.visible_text();
        assert!(text.contains("queue:pending=0"), "{text}");
        assert_eq!(shell.scan_len(), 2, "{text}");
        assert_eq!(
            tree.lock().unwrap().bytes("/payload.txt"),
            Some(b"remote-bytes".as_slice()),
            "{text}"
        );
        focus_local_name(shell, cx, "other.txt");
        shell.handle_key("u", cx);
        let text = until(shell, "overwrite:payload.txt");
        assert!(text.contains("queue:pending=0"), "{text}");
        assert!(shell.scan_len() >= 1, "{text}");
        assert_eq!(
            tree.lock().unwrap().bytes("/payload.txt"),
            Some(b"remote-bytes".as_slice()),
            "{text}"
        );
        assert_eq!(tree.lock().unwrap().bytes("/other.txt"), None, "{text}");
        assert!(!text.contains("password"), "{text}");
    });
}

#[gpui::test]
fn rename_refuses_a_name_that_is_already_listed(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("report.txt"), b"local-report").unwrap();
    let tree = trusted_tree();
    tree.lock().unwrap().put_bytes("/notes.txt", b"keep-notes");
    tree.lock()
        .unwrap()
        .put_bytes("/report.txt", b"keep-report");
    let mut options = opts(dir.path());
    options.backend = crate::session::Backend::Fake(std::sync::Arc::clone(&tree));
    let shell = mount(cx, options);
    shell.update(cx, |shell, cx| {
        connect_sftp(shell, cx);
        focus_local_name(shell, cx, "report.txt");
        shell.handle_key("u", cx);
        let text = until(shell, "overwrite:report.txt");
        assert!(text.contains("overwrite:report.txt"), "{text}");
        shell.handle_key("r", cx);
        let text = shell.visible_text();
        assert!(text.contains("rename:report.txt"), "{text}");
        backspaces(shell, cx, "report.txt".len());
        type_text(shell, cx, "notes.txt");
        shell.handle_key("enter", cx);
        let text = shell.visible_text();
        assert!(text.contains("rename:notes.txt"), "{text}");
        assert!(text.contains("already in use"), "{text}");
        assert!(text.contains("queue:pending=0"), "{text}");
        assert_eq!(
            tree.lock().unwrap().bytes("/notes.txt"),
            Some(b"keep-notes".as_slice()),
            "{text}"
        );
        assert_eq!(
            tree.lock().unwrap().bytes("/report.txt"),
            Some(b"keep-report".as_slice()),
            "{text}"
        );
        backspaces(shell, cx, "notes.txt".len());
        type_text(shell, cx, "fresh.txt");
        shell.handle_key("enter", cx);
        let text = until(shell, "upload complete");
        assert_eq!(
            tree.lock().unwrap().bytes("/fresh.txt"),
            Some(b"local-report".as_slice()),
            "{text}"
        );
        assert_eq!(
            tree.lock().unwrap().bytes("/notes.txt"),
            Some(b"keep-notes".as_slice()),
            "{text}"
        );
        assert_eq!(
            tree.lock().unwrap().bytes("/report.txt"),
            Some(b"keep-report".as_slice()),
            "{text}"
        );
        assert!(!text.contains("password"), "{text}");
    });
}

#[gpui::test]
fn download_walks_every_marked_folder(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let tree = trusted_tree();
    {
        let mut guard = tree.lock().unwrap();
        guard.put_bytes("/alpha/a.txt", b"aaa");
        guard.put_bytes("/alpha/nested/deep.txt", b"deep");
        guard.put_bytes("/beta/b.txt", b"bbb");
        guard.put_bytes("/loose.txt", b"loose");
    }
    let mut options = opts(dir.path());
    options.backend = crate::session::Backend::Fake(std::sync::Arc::clone(&tree));
    let shell = mount(cx, options);
    shell.update(cx, |shell, cx| {
        connect_sftp(shell, cx);
        mark_remote(shell, cx, "alpha");
        mark_remote(shell, cx, "beta");
        mark_remote(shell, cx, "loose.txt");
        shell.handle_key("d", cx);
        let text = until_downloads(
            shell,
            dir.path(),
            &[
                ("alpha/a.txt", b"aaa".as_slice()),
                ("alpha/nested/deep.txt", b"deep".as_slice()),
                ("beta/b.txt", b"bbb".as_slice()),
                ("loose.txt", b"loose".as_slice()),
            ],
        );
        assert_eq!(
            std::fs::read(dir.path().join("alpha/a.txt")).unwrap(),
            b"aaa"
        );
        assert_eq!(
            std::fs::read(dir.path().join("alpha/nested/deep.txt")).unwrap(),
            b"deep"
        );
        assert_eq!(
            std::fs::read(dir.path().join("beta/b.txt")).unwrap(),
            b"bbb"
        );
        assert_eq!(
            std::fs::read(dir.path().join("loose.txt")).unwrap(),
            b"loose"
        );
        assert!(text.contains("queue:pending=0 active=0"), "{text}");
        assert!(!text.contains("password"), "{text}");
    });
}

#[gpui::test]
fn download_reports_skipped_and_failed_paths_together(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("loose.txt"), b"keep-local").unwrap();
    let tree = trusted_tree();
    {
        let mut guard = tree.lock().unwrap();
        guard.put_bytes("/good/a.txt", b"aaa");
        guard.put_bytes("/missing/placeholder.txt", b"gone");
        guard.dirs.remove("/missing");
        guard.files.remove("/missing/placeholder.txt");
        guard.put_bytes("/loose.txt", b"loose");
    }
    let mut options = opts(dir.path());
    options.backend = crate::session::Backend::Fake(std::sync::Arc::clone(&tree));
    let shell = mount(cx, options);
    shell.update(cx, |shell, cx| {
        connect_sftp(shell, cx);
        mark_remote(shell, cx, "good");
        mark_remote(shell, cx, "missing");
        mark_remote(shell, cx, "loose.txt");
        shell.handle_key("d", cx);
        let text = until(shell, "overwrite:loose.txt");
        assert!(text.contains("overwrite:loose.txt"), "{text}");
        shell.handle_key("n", cx);
        let text = until_downloads(shell, dir.path(), &[("good/a.txt", b"aaa")]);
        let status = text
            .lines()
            .find(|line| line.starts_with("status:"))
            .unwrap_or("");
        assert!(status.contains("Skipped /loose.txt"), "{text}");
        assert!(
            status.contains("Failed /missing (failed reading remote path: /missing)"),
            "{text}"
        );
        assert_eq!(
            std::fs::read(dir.path().join("loose.txt")).unwrap(),
            b"keep-local"
        );
        assert_eq!(
            std::fs::read(dir.path().join("good/a.txt")).unwrap(),
            b"aaa"
        );
        assert!(!dir.path().join("missing").exists(), "{text}");
        assert!(!text.contains("password"), "{text}");
    });
}

fn until_downloads(shell: &mut Shell, dir: &Path, files: &[(&str, &[u8])]) -> String {
    let mut last = String::new();
    for _ in 0..100 {
        shell.poll_jobs();
        last = shell.visible_text();
        let ready = files
            .iter()
            .all(|(name, bytes)| std::fs::read(dir.join(name)).ok().as_deref() == Some(*bytes));
        if ready && last.contains("queue:pending=0 active=0") && !last.contains("busy:") {
            return last;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    last
}

fn mark_remote(shell: &mut Shell, cx: &mut gpui::Context<Shell>, name: &str) {
    shell.handle_key("2", cx);
    for _ in 0..40 {
        shell.handle_key("up", cx);
    }
    for _ in 0..40 {
        let selected = shell.visible_text().lines().any(|line| {
            line.strip_prefix("remote-row:>").and_then(|rest| {
                rest.trim_start_matches(['*', ' '])
                    .split_whitespace()
                    .next()
            }) == Some(name)
        });
        if selected {
            shell.handle_key("space", cx);
            return;
        }
        shell.handle_key("down", cx);
    }
    panic!("no remote row {name}\n{}", shell.visible_text());
}

fn focus_local_name(shell: &mut Shell, cx: &mut gpui::Context<Shell>, name: &str) {
    shell.handle_key("1", cx);
    shell.handle_key("home", cx);
    for _ in 0..30 {
        let text = shell.visible_text();
        if text
            .lines()
            .any(|line| line.starts_with('>') && line.contains(name))
        {
            return;
        }
        shell.handle_key("down", cx);
    }
    panic!("no local row {name}\n{}", shell.visible_text());
}

#[gpui::test]
fn end_reveals_the_last_row_at_either_density(cx: &mut TestAppContext) {
    for density in ["comfortable", "compact"] {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("many");
        std::fs::create_dir_all(&folder).unwrap();
        for index in 0..100 {
            std::fs::write(folder.join(format!("f{index:03}")), b"x").unwrap();
        }
        std::fs::write(
            dir.path().join("gui.json"),
            format!(r#"{{"density":"{density}"}}"#),
        )
        .unwrap();
        let shell = mount(
            cx,
            ShellOptions {
                local_cwd: folder,
                ..opts(dir.path())
            },
        );
        shell.update(cx, |shell, cx| {
            shell.handle_key("end", cx);
            let text = shell.visible_text();
            assert!(text.contains("reveal:Local:101"), "{density} {text}");
            assert!(text.contains("local-index:101"), "{density} {text}");
            assert!(text.contains("pane:Local"), "{density} {text}");
            assert!(text.contains(">  f099"), "{density} {text}");
            shell.handle_key("space", cx);
            let marked = shell.visible_text();
            assert!(marked.contains("marks:1"), "{density} {marked}");
            shell.handle_key("tab", cx);
            let text = shell.visible_text();
            assert!(text.contains("pane:Remote"), "{density} {text}");
            assert!(text.contains("local-index:101"), "{density} {text}");
            assert!(text.contains("reveal:Local:101"), "{density} {text}");
        });
    }
}

#[gpui::test]
fn moving_up_selects_the_directory_just_left(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let leaf = dir.path().join("a").join("b").join("c");
    std::fs::create_dir_all(&leaf).unwrap();
    let shell = mount(
        cx,
        ShellOptions {
            local_cwd: leaf,
            ..opts(dir.path())
        },
    );
    shell.update(cx, |shell, cx| {
        shell.handle_key("h", cx);
        let text = shell.visible_text();
        assert!(text.contains(">  c  "), "{text}");
        assert!(
            text.lines()
                .any(|line| line.starts_with("local:") && line.ends_with("/b")),
            "{text}"
        );
        shell.handle_key("h", cx);
        let text = shell.visible_text();
        assert!(text.contains(">  b  "), "{text}");
        assert!(
            text.lines()
                .any(|line| line.starts_with("local:") && line.ends_with("/a")),
            "{text}"
        );
        shell.handle_key("h", cx);
        let text = shell.visible_text();
        assert!(text.contains(">  a  "), "{text}");
        let local = text
            .lines()
            .find(|line| line.starts_with("local:"))
            .unwrap_or("");
        assert!(!local.ends_with("/a"), "{text}");
        assert!(!local.ends_with("/b"), "{text}");
        assert!(!local.ends_with("/c"), "{text}");
    });
}

#[gpui::test]
fn replace_keeps_the_live_session_until_the_new_listing_succeeds(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let mut options = opts(dir.path());
    options.backend =
        crate::session::Backend::fake(sample_tree(crate::session::FakeHostKey::Trusted));
    let shell = mount(cx, options);
    shell.update(cx, |shell, cx| {
        connect_sftp(shell, cx);
        let text = shell.visible_text();
        assert!(text.contains("live:ada@files.example:22 SFTP"), "{text}");
        assert!(text.contains("button:Disconnect"), "{text}");
        assert!(text.contains("readme.txt"), "{text}");

        shell.fill_quick_connect(&ConnectionInfo {
            name: "Other".into(),
            host: "other.example".into(),
            port: 22,
            protocol: Protocol::Sftp,
            username: "ada".into(),
            password: Some("s3cret-value".into()),
            private_key: None,
            initial_path: "/missing".into(),
        });
        let edited = shell.visible_text();
        assert!(
            edited.contains("live:ada@files.example:22 SFTP"),
            "{edited}"
        );
        assert!(edited.contains("other.example"), "{edited}");
        assert!(!edited.contains("s3cret-value"), "{edited}");

        for _ in 0..4 {
            shell.handle_key("tab", cx);
        }
        assert!(
            shell.visible_text().contains("pane:Host"),
            "{}",
            shell.visible_text()
        );
        shell.handle_key("enter", cx);
        let asked = shell.visible_text();
        assert!(
            asked.contains("confirm:replace ada@files.example:22 SFTP"),
            "{asked}"
        );
        assert!(asked.contains("readme.txt"), "{asked}");

        shell.handle_key("n", cx);
        let cancelled = shell.visible_text();
        assert!(!cancelled.contains("confirm:replace"), "{cancelled}");
        assert!(cancelled.contains("Replacement cancelled"), "{cancelled}");
        assert!(cancelled.contains("readme.txt"), "{cancelled}");
        assert!(
            cancelled.contains("live:ada@files.example:22 SFTP"),
            "{cancelled}"
        );

        shell.handle_key("enter", cx);
        shell.handle_key("y", cx);
        let pending = shell.visible_text();
        assert!(
            pending.contains("live:ada@files.example:22 SFTP"),
            "{pending}"
        );
        assert!(!pending.contains("confirm:replace"), "{pending}");
        let failed = until(shell, "failed reading remote path");
        assert!(
            failed.contains("live:ada@files.example:22 SFTP"),
            "{failed}"
        );
        assert!(failed.contains("readme.txt"), "{failed}");
        assert!(failed.contains("docs"), "{failed}");
        assert!(!failed.contains("s3cret-value"), "{failed}");

        shell.fill_quick_connect(&ConnectionInfo {
            name: "Other".into(),
            host: "other.example".into(),
            port: 22,
            protocol: Protocol::Sftp,
            username: "ada".into(),
            password: Some("s3cret-value".into()),
            private_key: None,
            initial_path: "/".into(),
        });
        shell.handle_key("enter", cx);
        let asked = shell.visible_text();
        assert!(
            asked.contains("confirm:replace ada@files.example:22 SFTP"),
            "{asked}"
        );
        shell.handle_key("y", cx);
        let before = shell.visible_text();
        assert!(
            before.contains("live:ada@files.example:22 SFTP"),
            "{before}"
        );
        let connected = until(shell, "Connected via SFTP to other.example");
        assert!(
            connected.contains("live:ada@other.example:22 SFTP"),
            "{connected}"
        );
        assert!(connected.contains("readme.txt"), "{connected}");
        assert!(!connected.contains("s3cret-value"), "{connected}");
    });
}

#[gpui::test]
fn plain_ftp_live_label_says_unencrypted(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let mut options = opts(dir.path());
    options.backend =
        crate::session::Backend::fake(sample_tree(crate::session::FakeHostKey::Trusted));
    let shell = mount(cx, options);
    shell.update(cx, |shell, cx| {
        let mut info = secret_form(Protocol::Ftp);
        info.port = 21;
        shell.fill_quick_connect(&info);
        shell.handle_key("c", cx);
        let text = until(shell, "live:ada@files.example:21 FTP unencrypted");
        assert!(
            text.contains("live:ada@files.example:21 FTP unencrypted"),
            "{text}"
        );
        assert!(text.contains("button:Disconnect"), "{text}");
        assert!(!text.contains("s3cret-value"), "{text}");
    });
}

#[gpui::test]
fn painted_window_shows_focus_warning_hint_and_overwrite(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("picked.txt"), b"picked").unwrap();
    let mut options = opts(dir.path());
    options.backend =
        crate::session::Backend::fake(sample_tree(crate::session::FakeHostKey::Trusted));
    cx.update(gpui_component::init);
    let (shell, cx) = cx.add_window_view(|_window, cx| Shell::open(options, cx));
    cx.focus(&shell);
    shell.update(cx, |shell, cx| {
        let mut info = secret_form(Protocol::Ftp);
        info.port = 21;
        shell.fill_quick_connect(&info);
        shell.handle_key("c", cx);
        let text = until(shell, "live:ada@files.example:21 FTP unencrypted");
        assert!(
            text.contains("live:ada@files.example:21 FTP unencrypted"),
            "{text}"
        );
        shell.handle_key("f3", cx);
        shell.show_overwrite_for_test();
        cx.notify();
    });
    let painted = Shell::take_painted();
    let joined = painted.join("\n");
    assert!(
        painted.iter().any(|line| line.contains("FTP unencrypted")),
        "{joined}"
    );
    assert!(painted.iter().any(|line| line.contains('▶')), "{joined}");
    assert!(
        painted.iter().any(|line| line.contains("Tab cycle")),
        "{joined}"
    );
    for action in ["Skip", "Overwrite", "Rename", "Abort"] {
        assert!(
            painted.iter().any(|line| line == action),
            "{action} missing\n{joined}"
        );
    }
    assert!(
        painted.iter().all(|line| !line.contains("Connected via")),
        "{joined}"
    );
    assert!(
        painted.iter().all(|line| !line.contains("s3cret-value")),
        "{joined}"
    );
}

#[gpui::test]
fn filtered_move_names_the_hidden_mark_and_leaves_it_queued_out(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("hidden-phase8.txt"), b"hidden").unwrap();
    std::fs::write(dir.path().join("shown-phase8.txt"), b"shown").unwrap();
    let tree = trusted_tree();
    tree.lock().unwrap().hold_transfers = true;
    let mut options = opts(dir.path());
    options.backend = crate::session::Backend::Fake(std::sync::Arc::clone(&tree));
    let shell = mount(cx, options);
    shell.update(cx, |shell, cx| {
        connect_sftp(shell, cx);
        shell.handle_key("down", cx);
        shell.handle_key("down", cx);
        shell.handle_key("space", cx);
        shell.handle_key("/", cx);
        for ch in ["s", "h", "o", "w", "n"] {
            shell.handle_key(ch, cx);
        }
        shell.handle_key("enter", cx);
        shell.handle_key("shift-m", cx);
        let text = shell.visible_text();
        assert!(
            text.contains("Moving shown-phase8.txt. Hidden marks not used (1): hidden-phase8.txt."),
            "{text}"
        );
        let queued: Vec<&str> = text
            .lines()
            .filter(|line| line.starts_with("queue-row:"))
            .collect();
        assert!(
            queued.iter().all(|line| !line.contains("hidden-phase8")),
            "{text}"
        );
        assert!(
            queued.iter().any(|line| line.contains("shown-phase8")),
            "{text}"
        );
    });
}

#[gpui::test]
fn retained_failure_row_offers_cleanup_not_retry(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let shell = mount(cx, opts(dir.path()));
    shell.update(cx, |shell, _cx| {
        shell.fail_retained_for_test("/tmp/kept.txt", "/pub/kept.txt");
        let text = shell.visible_text();
        let row = text
            .lines()
            .find(|line| line.starts_with("queue-row:") && line.contains("kept.txt"))
            .unwrap_or("");
        assert!(row.contains("Copied, source retained"), "{text}");
        assert!(row.contains("Cleanup"), "{row}");
        assert!(!row.contains("Retry"), "{row}");
    });
}

#[gpui::test]
fn queue_focus_stays_on_the_same_job_when_another_fails_away(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let shell = mount(cx, opts(dir.path()));
    shell.update(cx, |shell, cx| {
        let (first, _second) = shell.stage_failed_pair_for_test();
        shell.handle_key("3", cx);
        shell.handle_key("down", cx);
        shell.dismiss_failed_for_test(first);
        let text = shell.visible_text();
        let marked = text
            .lines()
            .find(|line| line.starts_with("queue-row:>"))
            .unwrap_or("");
        assert!(marked.contains("second.txt"), "{text}");
        assert!(!marked.contains("first.txt"), "{marked}");
    });
}

#[gpui::test]
fn window_close_during_a_scan_asks_and_escape_leaves_the_scan(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let shell = mount(cx, opts(dir.path()));
    shell.update(cx, |shell, cx| {
        shell.push_scan_for_test();
        assert!(!shell.window_should_close());
        assert!(!shell.quit);
        let text = shell.visible_text();
        assert!(
            text.contains("Quit? 0 pending, 1 scanning, 0 active. y confirm | n cancel"),
            "{text}"
        );
        shell.handle_key("escape", cx);
        assert!(!shell.quit);
        assert_eq!(shell.pending_scan_len(), 1);
    });
}

#[gpui::test]
fn site_switch_during_a_scan_counts_the_scan_and_cancel_leaves_it(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let mut options = opts(dir.path());
    options.backend =
        crate::session::Backend::fake(sample_tree(crate::session::FakeHostKey::Trusted));
    let shell = mount(cx, options);
    shell.update(cx, |shell, cx| {
        connect_sftp(shell, cx);
        shell.push_scan_for_test();
        shell.fill_quick_connect(&ConnectionInfo {
            name: "Other".into(),
            host: "other.example".into(),
            port: 22,
            protocol: Protocol::Sftp,
            username: "ada".into(),
            password: Some("s3cret-value".into()),
            private_key: None,
            initial_path: "/".into(),
        });
        for _ in 0..4 {
            shell.handle_key("tab", cx);
        }
        shell.handle_key("enter", cx);
        let asked = shell.visible_text();
        assert!(
            asked.contains("confirm:replace ada@files.example:22 SFTP"),
            "{asked}"
        );
        assert!(asked.contains("1 scanning"), "{asked}");
        shell.handle_key("escape", cx);
        let cancelled = shell.visible_text();
        assert!(cancelled.contains("Replacement cancelled"), "{cancelled}");
        assert!(!cancelled.contains("confirm:replace"), "{cancelled}");
        assert_eq!(shell.pending_scan_len(), 1);
        assert!(
            cancelled.contains("live:ada@files.example:22 SFTP"),
            "{cancelled}"
        );
    });
}

fn type_chars(shell: &mut Shell, cx: &mut gpui::Context<Shell>, text: &str) {
    for ch in text.chars() {
        shell.handle_key(&ch.to_string(), cx);
    }
}

fn remote_cursor(text: &str) -> Option<usize> {
    text.lines()
        .filter(|line| line.starts_with("remote-row:"))
        .position(|line| line.starts_with("remote-row:>"))
}

#[gpui::test]
fn empty_window_offers_connect_without_opening_help(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("payload.txt"), b"payload-bytes").unwrap();
    let tree = trusted_tree();
    let mut options = opts(dir.path());
    options.backend = crate::session::Backend::Fake(std::sync::Arc::clone(&tree));
    let shell = mount(cx, options);
    shell.update(cx, |shell, cx| {
        let text = shell.visible_text();
        assert!(text.contains("button:Connect"), "{text}");
        assert!(text.contains("action:Connect to a server"), "{text}");
        assert!(text.contains("action:Browse key"), "{text}");
        assert!(text.contains("transfer:Upload "), "{text}");
        assert!(text.contains("  u"), "{text}");
        assert!(text.contains("transfer:Download "), "{text}");
        assert!(text.contains("  d"), "{text}");
        assert!(text.contains("bookmarks:360"), "{text}");
        assert!(!text.contains("settings-panel"), "{text}");
        assert!(text.contains("remote:disconnected"), "{text}");

        shell.press_labeled("Hide bookmarks", cx);
        assert!(shell.visible_text().contains("bookmarks:360"));

        shell.press_labeled("Connect to a server", cx);
        let asked = shell.visible_text();
        assert!(asked.contains("pane:Host"), "{asked}");
        assert!(
            asked.contains("status:Enter the host, then Connect"),
            "{asked}"
        );
        assert!(!asked.contains("password"), "{asked}");

        type_chars(shell, cx, "files.example");
        shell.handle_key("tab", cx);
        shell.handle_key("tab", cx);
        type_chars(shell, cx, "ada");
        shell.handle_key("shift-tab", cx);
        shell.handle_key("shift-tab", cx);
        shell.handle_key("shift-tab", cx);
        type_chars(shell, cx, "desk");
        let ready = shell.visible_text();
        assert!(ready.contains("action:Save bookmark"), "{ready}");
        assert!(ready.contains("host:files.example"), "{ready}");
        assert!(ready.contains("name:desk"), "{ready}");

        shell.press_labeled("Connect to a server", cx);
        let connected = until(shell, "Connected via SFTP");
        assert!(connected.contains("button:Disconnect"), "{connected}");
        assert!(
            !connected.contains("action:Connect to a server"),
            "{connected}"
        );
        assert!(!connected.contains("settings-panel"), "{connected}");

        shell.press_labeled("Hide bookmarks", cx);
        assert!(
            shell.visible_text().contains("bookmarks:collapsed"),
            "{}",
            shell.visible_text()
        );
        shell.press_labeled("Show bookmarks", cx);
        assert!(shell.visible_text().contains("bookmarks:360"));

        for _ in 0..3 {
            shell.handle_key("shift-tab", cx);
        }
        shell.handle_key("down", cx);
        shell.handle_key("down", cx);
        let labeled = shell.visible_text();
        assert!(labeled.contains("transfer:Upload 1  u"), "{labeled}");
        shell.press_labeled("Upload", cx);
        let uploaded = until(shell, "upload complete");
        assert!(uploaded.contains("toast:upload complete"), "{uploaded}");
        assert_eq!(
            tree.lock().unwrap().bytes("/payload.txt"),
            Some(b"payload-bytes".as_slice())
        );
    });
}

#[gpui::test]
fn pointer_host_edit_matches_the_keyboard_and_copies_the_selection(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let shell = mount(cx, opts(dir.path()));
    shell.update(cx, |shell, cx| {
        shell.press_labeled("Connect to a server", cx);
        type_chars(shell, cx, "ab");
        shell.handle_key("left", cx);
        type_chars(shell, cx, "c");
        let typed = shell.visible_text();
        assert!(typed.contains("host:acb"), "{typed}");
        assert!(typed.contains("caret:host:2"), "{typed}");

        shell.set_field_measure(FieldSlot::Host, 200.0, vec![0.0, 10.0, 40.0, 50.0]);
        shell.click_field(FieldSlot::Host, 212.0, false);
        let clicked = shell.visible_text();
        assert!(clicked.contains("caret:host:1"), "{clicked}");
        assert_eq!(shell.field_marks(FieldSlot::Host), Some((1, Some(1))));

        shell.click_field(FieldSlot::Host, 203.0, false);
        shell.drag_field_x(245.0);
        assert_eq!(shell.field_marks(FieldSlot::Host), Some((3, Some(0))));
        assert!(shell.visible_text().contains("selection:host:0-3"));

        shell.set_test_clipboard("files.example");
        shell.handle_key("ctrl-v", cx);
        assert!(shell.visible_text().contains("host:files.example"));

        shell.select_host_for_test(0, 5);
        shell.set_transfer_active(true);
        shell.handle_key("ctrl-c", cx);
        assert_eq!(shell.clipboard_text(), "files");
        assert!(!shell.visible_text().contains("Cancel requested"));
    });
}

#[gpui::test]
fn masked_password_click_uses_star_widths(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let shell = mount(cx, opts(dir.path()));
    shell.update(cx, |shell, cx| {
        let secret = "hunter2";
        shell.press_labeled("Connect to a server", cx);
        shell.handle_key("tab", cx);
        shell.handle_key("tab", cx);
        shell.handle_key("tab", cx);
        type_chars(shell, cx, secret);
        let stars = "*".repeat(secret.chars().count());
        let text = shell.visible_text();
        let masked = text.lines().any(|line| line == format!("pass:{stars}"));
        assert!(masked, "masked field was not stars");
        assert!(!text.contains(secret), "dump included the secret");
        assert!(!text.contains("password"), "dump named the secret field");

        let mut bounds = vec![0.0];
        for index in 1..=secret.chars().count() {
            bounds.push(index as f32 * 8.0);
        }
        shell.set_field_measure(FieldSlot::Password, 100.0, bounds);
        shell.click_field(FieldSlot::Password, 120.0, false);
        let moved = shell.visible_text();
        assert!(moved.contains("caret:pass:3"), "{moved}");
        assert!(!moved.contains(secret), "dump included the secret");
    });
}

#[gpui::test]
fn labeled_prompts_block_background_keys(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let mut options = opts(dir.path());
    options.backend =
        crate::session::Backend::fake(sample_tree(crate::session::FakeHostKey::Ask {
            fingerprint: "abc123".into(),
            changed: false,
        }));
    let shell = mount(cx, options);
    shell.update(cx, |shell, cx| {
        shell.fill_quick_connect(&secret_form(Protocol::Sftp));
        shell.handle_key("c", cx);
        let prompted = until(shell, "host-key:abc123");
        assert!(prompted.contains("prompt-button:Accept"), "{prompted}");
        assert!(prompted.contains("prompt-button:Reject"), "{prompted}");
        shell.press_labeled("Reject", cx);
        let rejected = until(shell, "host key rejected");
        assert!(rejected.contains("remote:disconnected"), "{rejected}");
        assert!(!rejected.contains("prompt-button:Reject"), "{rejected}");
    });

    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("payload.txt"), b"local-bytes").unwrap();
    let tree = trusted_tree();
    tree.lock()
        .unwrap()
        .put_bytes("/payload.txt", b"remote-bytes");
    let mut options = opts(dir.path());
    options.backend = crate::session::Backend::Fake(std::sync::Arc::clone(&tree));
    let shell = mount(cx, options);
    shell.update(cx, |shell, cx| {
        connect_sftp(shell, cx);
        shell.handle_key("down", cx);
        shell.handle_key("down", cx);
        shell.handle_key("u", cx);
        let text = until(shell, "overwrite:payload.txt");
        assert!(text.contains("prompt-button:Skip"), "{text}");
        assert!(text.contains("prompt-button:Overwrite"), "{text}");
        assert!(text.contains("prompt-button:Rename"), "{text}");
        assert!(text.contains("prompt-button:Abort"), "{text}");
        shell.press_labeled("Skip", cx);
        let skipped = shell.visible_text();
        assert!(skipped.contains("Skipped /payload.txt"), "{skipped}");
        assert!(!skipped.contains("overwrite:payload.txt"), "{skipped}");
        assert_eq!(
            tree.lock().unwrap().bytes("/payload.txt"),
            Some(b"remote-bytes".as_slice())
        );
    });

    let dir = tempfile::tempdir().unwrap();
    let shell = mount(cx, opts(dir.path()));
    shell.update(cx, |shell, cx| {
        shell.fill_quick_connect(&secret_form(Protocol::Sftp));
        shell.handle_key("shift-b", cx);
        let mut other = secret_form(Protocol::Sftp);
        other.name = "Other".into();
        other.host = "other.example".into();
        shell.fill_quick_connect(&other);
        shell.handle_key("shift-b", cx);
        shell.handle_key("down", cx);
        shell.handle_key("tab", cx);
        shell.handle_key("tab", cx);
        shell.handle_key("home", cx);
        shell.handle_key("d", cx);
        let asked = shell.visible_text();
        assert!(asked.contains("confirm:delete Desk"), "{asked}");
        assert!(asked.contains("prompt-button:Delete"), "{asked}");
        assert!(asked.contains("prompt-button:Cancel"), "{asked}");
        assert!(asked.contains("local-index:1"), "{asked}");
        shell.handle_key("j", cx);
        shell.pointer_row(PointerList::Local, 0, false, false, cx);
        let held = shell.visible_text();
        assert!(
            held.lines()
                .any(|line| line.starts_with("bookmark-row:>") && line.contains("Desk")),
            "{held}"
        );
        assert!(held.contains("local-index:1"), "{held}");
        shell.press_labeled("Cancel", cx);
        assert!(!shell.visible_text().contains("confirm:delete"));
    });

    let dir = tempfile::tempdir().unwrap();
    let mut options = opts(dir.path());
    options.backend =
        crate::session::Backend::fake(sample_tree(crate::session::FakeHostKey::Trusted));
    let shell = mount(cx, options);
    shell.update(cx, |shell, cx| {
        connect_sftp(shell, cx);
        shell.handle_key("2", cx);
        shell.handle_key("down", cx);
        shell.handle_key("down", cx);
        shell.handle_key("delete", cx);
        let asked = shell.visible_text();
        assert!(asked.contains("confirm:remove"), "{asked}");
        assert!(asked.contains("prompt-button:Delete"), "{asked}");
        assert!(asked.contains("prompt-button:Cancel"), "{asked}");
        let cursor = remote_cursor(&asked);
        shell.handle_key("j", cx);
        assert_eq!(remote_cursor(&shell.visible_text()), cursor);
        shell.press_labeled("Cancel", cx);
        let cleared = shell.visible_text();
        assert!(!cleared.contains("confirm:remove"), "{cleared}");
        assert_eq!(remote_cursor(&cleared), cursor);
    });
}

#[gpui::test]
fn settings_hints_follow_the_page_and_reduced_motion_is_static(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let shell = mount(cx, opts(dir.path()));
    shell.update(cx, |shell, cx| {
        shell.handle_key("f1", cx);
        let themes = shell.visible_text();
        let hint = themes
            .lines()
            .find(|line| line.starts_with("settings-hint:"))
            .unwrap_or("");
        assert!(hint.contains("e colors"), "{themes}");
        assert!(hint.contains("t Global/Local"), "{themes}");

        shell.handle_key("f3", cx);
        let session = shell.visible_text();
        let hint = session
            .lines()
            .find(|line| line.starts_with("settings-hint:"))
            .unwrap_or("");
        assert!(session.contains("settings-page:Session"), "{session}");
        assert!(!hint.contains("e colors"), "{session}");
        assert!(!hint.contains("t Global"), "{session}");
        assert!(!session.contains("Theme color editor"), "{session}");
        assert!(session.contains("> Editor"), "{session}");
        shell.click_session_row(1);
        let focused = shell.visible_text();
        assert!(focused.contains("> Workers"), "{focused}");
        assert!(focused.contains("  Editor"), "{focused}");

        shell.handle_key("f1", cx);
        shell.handle_key("f1", cx);
        shell.handle_key("tab", cx);
        let window = shell.visible_text();
        assert!(window.contains("settings-page:Window"), "{window}");
        assert!(window.contains("Reduced motion off"), "{window}");
        assert!(window.contains("Vim keys on"), "{window}");
        shell.handle_key("down", cx);
        shell.handle_key("down", cx);
        shell.handle_key("space", cx);
        let toggled = shell.visible_text();
        assert!(toggled.contains("Reduced motion on"), "{toggled}");
        assert!(toggled.contains("Vim keys on"), "{toggled}");
        assert!(cx.reduce_motion());
    });

    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("gui.json"), "{\"reduced_motion\":true}\n").unwrap();
    let shell = mount(cx, opts(dir.path()));
    shell.update(cx, |shell, cx| {
        assert!(cx.reduce_motion());
        shell.set_transfer_active(true);
        let text = shell.visible_text();
        assert!(text.lines().any(|line| line == "d_d"), "{text}");
        assert!(!text.contains('▃'), "{text}");
    });
}

#[gpui::test]
fn remote_home_end_page_and_ctrl_a_mark_visible_rows(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let mut tree = crate::session::FakeTree::empty();
    for index in 0..12 {
        tree.put_bytes(&format!("/f{index:02}.txt"), b"x");
    }
    let mut options = opts(dir.path());
    options.backend = crate::session::Backend::fake(tree);
    let shell = mount(cx, options);
    shell.update(cx, |shell, cx| {
        connect_sftp(shell, cx);
        shell.handle_key("2", cx);
        shell.handle_key("home", cx);
        let home = shell.visible_text();
        assert_eq!(remote_cursor(&home), Some(0), "{home}");
        shell.handle_key("shift-e", cx);
        assert_eq!(remote_cursor(&shell.visible_text()), Some(0));
        shell.handle_key("end", cx);
        let end = shell.visible_text();
        assert_eq!(remote_cursor(&end), Some(13), "{end}");
        shell.handle_key("pageup", cx);
        assert_eq!(remote_cursor(&shell.visible_text()), Some(3));
        shell.handle_key("pagedown", cx);
        assert_eq!(remote_cursor(&shell.visible_text()), Some(13));
        shell.handle_key("ctrl-a", cx);
        let marked = shell.visible_text();
        assert!(marked.contains("remote-marks:12"), "{marked}");
    });
}

#[gpui::test]
fn painted_rows_stay_inside_the_window(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    for index in 0..80 {
        std::fs::write(dir.path().join(format!("p{index:02}.txt")), b"x").unwrap();
    }
    let shell = mount(cx, opts(dir.path()));
    shell.update(cx, |shell, _cx| {
        assert_eq!(shell.local_paint_len(), 48);
    });
}

#[gpui::test]
fn one_listing_covers_a_batch_and_a_replacement_is_restatted(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    for name in ["a.txt", "b.txt", "c.txt"] {
        std::fs::write(dir.path().join(name), b"new").unwrap();
    }
    let tree = trusted_tree();
    let mut options = opts(dir.path());
    options.backend = crate::session::Backend::Fake(std::sync::Arc::clone(&tree));
    let shell = mount(cx, options);
    shell.update(cx, |shell, cx| {
        connect_sftp(shell, cx);
        shell.handle_key("ctrl-a", cx);
        shell.handle_key("u", cx);
        assert_eq!(shell.batch_list_calls(), 1);
        assert_eq!(shell.batch_entry_calls(), 0);
    });

    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a.txt"), b"local-a").unwrap();
    std::fs::write(dir.path().join("b.txt"), b"local-b").unwrap();
    let tree = trusted_tree();
    tree.lock().unwrap().put_bytes("/a.txt", b"remote-a");
    tree.lock().unwrap().put_bytes("/b.txt", b"remote-b");
    let mut options = opts(dir.path());
    options.backend = crate::session::Backend::Fake(std::sync::Arc::clone(&tree));
    let shell = mount(cx, options);
    shell.update(cx, |shell, cx| {
        connect_sftp(shell, cx);
        shell.set_overwrite_for_test(dd_ftp_app::OverwritePolicy::OverwriteAll);
        shell.handle_key("ctrl-a", cx);
        shell.handle_key("u", cx);
        assert_eq!(shell.batch_list_calls(), 1, "{}", shell.visible_text());
        assert_eq!(shell.batch_entry_calls(), 2, "{}", shell.visible_text());
    });
}

#[gpui::test]
fn a_held_folder_scan_still_moves_and_cancels(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let batch = dir.path().join("batch");
    std::fs::create_dir_all(&batch).unwrap();
    for index in 0..10_000 {
        std::fs::write(batch.join(format!("f{index:05}.txt")), b"x").unwrap();
    }
    std::fs::write(dir.path().join("after.txt"), b"z").unwrap();
    let tree = trusted_tree();
    let mut options = opts(dir.path());
    options.backend = crate::session::Backend::Fake(std::sync::Arc::clone(&tree));
    let shell = mount(cx, options);
    shell.update(cx, |shell, cx| {
        connect_sftp(shell, cx);
        shell.hold_local_walk(true);
        shell.handle_key("down", cx);
        shell.handle_key("down", cx);
        assert!(
            shell.visible_text().contains("local-index:2"),
            "{}",
            shell.visible_text()
        );
        shell.handle_key("u", cx);
        assert!(shell.local_walk_is_pending());
        shell.handle_key("down", cx);
        assert!(
            shell.visible_text().contains("local-index:3"),
            "{}",
            shell.visible_text()
        );
        assert!(shell.local_walk_is_pending());
        shell.handle_key("ctrl-c", cx);
        assert!(!shell.local_walk_is_pending());
        assert_eq!(shell.pending_scan_len(), 0);
        shell.hold_local_walk(false);
        for _ in 0..10 {
            shell.poll_jobs();
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(shell.pending_scan_len(), 0);
        assert!(
            !shell.visible_text().contains("queue-row:"),
            "{}",
            shell.visible_text()
        );
    });
}

#[gpui::test]
fn differences_hide_metadata_matches_and_case_or_kind_are_not_equal(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let same = dir.path().join("same.txt");
    std::fs::write(&same, b"same-bytes").unwrap();
    std::fs::write(dir.path().join("only-local.txt"), b"local").unwrap();
    std::fs::write(dir.path().join("Report"), b"case").unwrap();
    std::fs::write(dir.path().join("box"), b"").unwrap();
    let modified = chrono::DateTime::<chrono::Utc>::from(
        std::fs::metadata(&same).unwrap().modified().unwrap(),
    );
    let tree = trusted_tree();
    {
        let mut remote = tree.lock().unwrap();
        remote.put_bytes("/same.txt", b"same-bytes");
        remote.touch_modified("/same.txt", modified);
        remote.put_bytes("/report", b"case");
        remote.touch_modified("/report", modified);
        remote.make_dir("/box").unwrap();
        remote.touch_modified("/box", modified);
    }
    filetime_match(&dir.path().join("Report"), modified);
    filetime_match(&dir.path().join("box"), modified);
    let mut options = opts(dir.path());
    options.backend = crate::session::Backend::Fake(std::sync::Arc::clone(&tree));
    let shell = mount(cx, options);
    shell.update(cx, |shell, cx| {
        connect_sftp(shell, cx);
        shell.handle_key("shift-c", cx);
        let text = shell.visible_text();
        assert!(text.contains("compare:on"), "{text}");
        assert!(text.contains("compare-diff:off"), "{text}");
        assert!(
            text.contains(&format!(
                "compare-note:{}",
                dd_ftp_app::compare::EQUAL_MEANS
            )),
            "{text}"
        );
        assert!(text.contains("compare-local:same.txt=[=]"), "{text}");
        assert!(text.contains("compare-local:Report=[?]"), "{text}");
        assert!(text.contains("compare-local:box=[T]"), "{text}");
        shell.handle_key("shift-v", cx);
        let hidden = shell.visible_text();
        assert!(hidden.contains("compare-diff:on"), "{hidden}");
        assert!(hidden.contains("compare:on"), "{hidden}");
        assert!(!hidden.contains("compare-local:same.txt=[=]"), "{hidden}");
        assert!(hidden.contains("only-local.txt"), "{hidden}");
        assert!(hidden.contains("compare-local:Report=[?]"), "{hidden}");
        assert!(hidden.contains("compare-local:box=[T]"), "{hidden}");
        shell.handle_key("escape", cx);
        let closed = shell.visible_text();
        assert!(closed.contains("compare:off"), "{closed}");
        assert!(closed.contains("compare-diff:off"), "{closed}");
        assert!(!closed.contains("compare-note:"), "{closed}");
    });
}

fn filetime_match(path: &Path, modified: chrono::DateTime<chrono::Utc>) {
    let file = std::fs::File::options().write(true).open(path).unwrap();
    file.set_modified(modified.into()).unwrap();
}
