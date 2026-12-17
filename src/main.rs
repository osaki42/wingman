//! Wingman (Rune) entry point: an accessory menu-bar app with an interactive orb overlay, a
//! click-through annotation overlay, and a status/settings/setup window.
//!
//! Host flags: `--say "text"`, `--menu`, `--setup`. Rune tooling flags (`--snap out.png`,
//! `--scene <name>`, `--at 0.5`, `--window menu`, …) pass through to `run_windows_with_args`.

#![forbid(unsafe_code)]

use wingman_rune::window;

fn main() {
    let raw: Vec<String> = std::env::args().skip(1).collect();
    let (cli, rune_args) = window::parse_cli(raw);
    #[cfg(target_os = "macos")]
    if cli.check_takeover {
        let report = wingman_hands::takeover_check::run();
        print!("{report}");
        let _ = std::fs::write(wingman_hands::logfile::log_path().with_file_name("takeover-check.txt"), report);
        return;
    }
    window::set_cli(cli);
    rune::run_windows_with_args(
        rune::RunOptions { accessory: true },
        rune_args,
        window::windows,
    );
}
