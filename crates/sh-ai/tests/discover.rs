//! Binary resolution and provider/menu status (U15 discovery scenarios).

mod common;

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use common::{FakeCli, FakeSpec};
use sh_ai::discover::{LOGIN_SHELL_END, LOGIN_SHELL_START, filter_path_entries, merge_path_vars};
use sh_ai::{
    AgyCli, AiCli, Availability, ClaudeCli, CodexCli, DiscoveryContext, DiscoveryError, GeminiCli,
    ProviderId, RunOptions, active_provider, ai_menu_state, default_provider,
    parse_login_shell_output, provider_status, resolve_binary,
};

fn join(paths: &[&Path]) -> OsString {
    std::env::join_paths(paths).unwrap()
}

fn canon(p: &Path) -> PathBuf {
    std::fs::canonicalize(p).unwrap()
}

#[test]
fn planted_binary_in_project_with_dot_on_path_is_not_chosen() {
    let legit = FakeCli::new("claude", &FakeSpec::responding("{}"));
    let project = tempfile::tempdir().unwrap();
    let planted = FakeCli::create_in(project.path(), "claude", &FakeSpec::responding("{}"));
    assert!(planted.exists());

    // `.` first (pointing at the project if it were the cwd), then an empty entry, then the
    // legitimate install.
    let mut path = OsString::from(".");
    path.push(if cfg!(windows) { ";" } else { ":" });
    path.push(if cfg!(windows) { ";" } else { ":" });
    path.push(legit.dir.path());
    let ctx = DiscoveryContext::new(path, Some(project.path()));

    let got = common::with_cwd(project.path(), || resolve_binary("claude", &ctx));

    let got = got.expect("legit binary resolves");
    assert!(got.is_absolute());
    assert_eq!(canon(&got), canon(&legit.path));
    assert_ne!(canon(&got), canon(&planted));
}

#[test]
fn only_relative_entries_means_not_found() {
    let project = tempfile::tempdir().unwrap();
    FakeCli::create_in(project.path(), "claude", &FakeSpec::responding("{}"));
    let ctx = DiscoveryContext::new(".", Some(project.path()));
    let got = common::with_cwd(project.path(), || resolve_binary("claude", &ctx));
    assert!(
        matches!(got, Err(DiscoveryError::NotFound { .. })),
        "{got:?}"
    );
}

#[test]
fn absolute_path_entry_inside_project_is_refused() {
    let project = tempfile::tempdir().unwrap();
    let bin = project.path().join("node_modules").join(".bin");
    std::fs::create_dir_all(&bin).unwrap();
    FakeCli::create_in(&bin, "claude", &FakeSpec::responding("{}"));
    let ctx = DiscoveryContext::new(join(&[&bin]), Some(project.path()));
    let got = resolve_binary("claude", &ctx);
    assert!(
        matches!(got, Err(DiscoveryError::InsideProject { .. })),
        "{got:?}"
    );

    // With a legitimate install later on PATH, that one wins.
    let legit = FakeCli::new("claude", &FakeSpec::responding("{}"));
    let ctx = DiscoveryContext::new(join(&[&bin, legit.dir.path()]), Some(project.path()));
    let got = resolve_binary("claude", &ctx).unwrap();
    assert_eq!(canon(&got), canon(&legit.path));
    // ...and the child PATH drops the in-project directory.
    let child = ctx.child_path().unwrap();
    let dirs: Vec<PathBuf> = std::env::split_paths(&child).collect();
    assert_eq!(dirs, vec![legit.dir.path().to_path_buf()]);
}

#[cfg(windows)]
#[test]
fn legit_cmd_shim_is_resolved_and_extensionless_sibling_skipped() {
    let legit = FakeCli::new("codex", &FakeSpec::responding("{}"));
    // An extensionless shell script next to it (as npm/git-bash installs leave) is not
    // spawnable on Windows and must be skipped.
    std::fs::write(legit.dir.path().join("codex"), "#!/bin/sh\n").unwrap();
    let ctx = DiscoveryContext::new(legit.path_var(), None);
    let got = resolve_binary("codex", &ctx).unwrap();
    assert_eq!(
        got.extension().unwrap().to_ascii_lowercase(),
        "cmd",
        "{got:?}"
    );
}

#[test]
fn filter_drops_empty_and_relative_entries() {
    let abs = std::env::temp_dir();
    let sep = if cfg!(windows) { ";" } else { ":" };
    let mut v = OsString::from("");
    for part in [
        OsString::from("."),
        OsString::from("bin"),
        OsString::from(""),
        abs.clone().into_os_string(),
        abs.clone().into_os_string(),
        OsString::from("~/x"),
    ] {
        v.push(&part);
        v.push(sep);
    }
    assert_eq!(filter_path_entries(&v), vec![abs]);
}

#[test]
fn none_found_disables_menu_with_explanation() {
    let empty = tempfile::tempdir().unwrap();
    let ctx = DiscoveryContext::new(empty.path().as_os_str(), None);
    let adapters: [&dyn AiCli; 4] = [
        &ClaudeCli::new(),
        &CodexCli::new(),
        &AgyCli::new(),
        &GeminiCli::new(),
    ];
    let statuses: Vec<_> = adapters
        .iter()
        .map(|a| provider_status(*a, &ctx, &RunOptions::default()))
        .collect();
    assert!(
        statuses.iter().all(
            |s| matches!(s.availability, Availability::Unavailable { .. }) && s.binary.is_none()
        )
    );
    assert_eq!(default_provider(&statuses), None);
    let menu = ai_menu_state(&statuses, Some(ProviderId::Claude), &[ProviderId::Claude]);
    assert!(!menu.enabled);
    assert_eq!(menu.active, None);
    let why = menu.explanation.unwrap();
    assert!(why.contains("No supported AI CLI"), "{why}");
    assert!(why.contains("claude") && why.contains("codex") && why.contains("agy"));
}

#[test]
fn found_but_unverified_needs_opt_in() {
    let fake = FakeCli::new("claude", &FakeSpec::responding("{}"));
    let ctx = DiscoveryContext::new(fake.path_var(), None);
    let st = vec![provider_status(
        &ClaudeCli::new(),
        &ctx,
        &RunOptions::default(),
    )];
    assert_eq!(
        default_provider(&st),
        None,
        "only verified providers become default"
    );
    let menu = ai_menu_state(&st, None, &[]);
    assert!(!menu.enabled);
    assert!(menu.explanation.unwrap().contains("Found claude"));
    assert_eq!(
        active_provider(&st, None, &[ProviderId::Claude]),
        Some(ProviderId::Claude)
    );
    let menu = ai_menu_state(&st, None, &[ProviderId::Claude]);
    assert!(menu.enabled);
    assert_eq!(menu.active, Some(ProviderId::Claude));
}

#[test]
fn login_shell_output_parsing() {
    let out = format!(
        "Last login: today\nwelcome banner\n{LOGIN_SHELL_START}/opt/homebrew/bin:/usr/bin{LOGIN_SHELL_END}\ntrailing"
    );
    assert_eq!(
        parse_login_shell_output(&out).as_deref(),
        Some("/opt/homebrew/bin:/usr/bin")
    );
    assert_eq!(parse_login_shell_output("no sentinels here"), None);
    assert_eq!(
        parse_login_shell_output(&format!("{LOGIN_SHELL_START}/usr/bin")),
        None
    );
    assert_eq!(
        parse_login_shell_output(&format!("{LOGIN_SHELL_START}{LOGIN_SHELL_END}")),
        None
    );
    assert_eq!(
        parse_login_shell_output(&format!(
            "{LOGIN_SHELL_END}{LOGIN_SHELL_START}/a{LOGIN_SHELL_END}"
        ))
        .as_deref(),
        Some("/a")
    );
}

#[test]
fn merge_appends_missing_entries_only() {
    let a = std::env::temp_dir();
    let b = a.join("extra-bin");
    let base = join(&[&a]);
    let extra = join(&[&a, &b]);
    let merged = merge_path_vars(&base, extra);
    let dirs: Vec<PathBuf> = std::env::split_paths(&merged).collect();
    assert_eq!(dirs, vec![a, b]);
}
