// TrayHawk: a small native Windows tray app that shows all your Claude Code sessions and accounts live.
//
// usage: trayhawk [--config <config.json>]
//        trayhawk --tray        after Windows start: no window, only the tray icon (click shows, next click hides)
//        trayhawk --snapshot <file.bmp> [--width 1500] [--height 950] [--dark | --light] [--lang en|sk] [--session <part of title>] [--row <part of step text>]
//                            [--snapshot-scrollbar rest|hover|drag] [--snapshot-scroll <0..100>] [--snapshot-search <text>] [--win10-fonts] [--snapshot-scale <1..3>]
//        trayhawk --demo     made-up accounts and sessions for screenshots (README, GIF); nothing real is read
//                            (with --snapshot also --demo-frame <0..15>: one deterministic frame of the GIF)
//        trayhawk --benchmark
//        trayhawk --write-icon <file.ico>
//        trayhawk --snapshot-tray-icons <folder>   (the usage tray icons in every colour and size, tray-icons.bmp)
//        trayhawk statusline [--then "<command>"] [--then-shell auto|cmd|bash|powershell]
//                             status line command for Claude Code: keeps the usage limits for the window (docs/limits.md)
//        trayhawk --version | --help
// An option it does not know ends it with a message and code 1: a mistyped --demo must not open the real sessions.
// From PowerShell and in Claude Code settings use trayhawk-cli.exe (src/cli_main.rs): it waits and keeps the exit code.
// Settings come from --config, otherwise from %APPDATA%\TrayHawk\config.json (docs/config.md); only the settings window
// writes them (crate::config_write).
#![windows_subsystem = "windows"]

use std::path::PathBuf;
use trayhawk::scrollbar::BarState;
use trayhawk::{config, demo, draw, ffi, statusline, window};

fn value(args: &[String], name: &str) -> Option<String> {
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned()
}

fn main() {
    // lossy: an argument that is not valid Unicode must not abort the status line
    let args: Vec<String> = std::env::args_os().map(|a| a.to_string_lossy().into_owned()).collect();
    // first of all (statusline, --version, --help): Claude Code runs the status line after every message
    if let Some(code) = trayhawk::cli::dispatch(args.get(1..).unwrap_or_default(), trayhawk::cli::Exe::Gui) {
        std::process::exit(code);
    }
    if let Some(problem) = trayhawk::cli::bad_option(args.get(1..).unwrap_or_default(), trayhawk::cli::WINDOW_OPTIONS) {
        trayhawk::cli::refuse(&problem);
        std::process::exit(1);
    }
    if let Some(output) = value(&args, "--write-icon") {
        ffi::attach_parent_console();
        let written = if statusline::inside_claude_folder(std::path::Path::new(&output)) {
            Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, "TrayHawk never writes into a .claude* folder"))
        } else {
            std::fs::write(&output, draw::ICON_BYTES)
        };
        match written {
            Ok(()) => println!("Icon {output}"),
            Err(e) => {
                eprintln!("Cannot write the icon: {e}");
                std::process::exit(1);
            }
        }
        return;
    }
    if let Some(folder) = value(&args, "--snapshot-tray-icons") {
        // hidden test switch: the usage icons in every colour and size, enlarged without smoothing (tray-icons.bmp), and
        // the same in the stand-in font for a Windows without Bahnschrift (tray-icons-fallback.bmp)
        ffi::attach_parent_console();
        let dir = PathBuf::from(&folder);
        let out = dir.join("tray-icons.bmp");
        let written = if statusline::inside_claude_folder(&dir) {
            Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, "TrayHawk never writes into a .claude* folder"))
        } else {
            let (px, w, h) = trayhawk::tray_icon::sheet(4);
            let (fpx, fw, fh) = trayhawk::tray_icon::sheet_in(4, trayhawk::tray_icon::FACE_FALLBACK);
            std::fs::create_dir_all(&dir)
                .and_then(|_| draw::save_bmp(&out, &px, w, h))
                .and_then(|_| draw::save_bmp(&dir.join("tray-icons-fallback.bmp"), &fpx, fw, fh))
                .and_then(|_| {
                    // the README picture: one large icon of each colour on a dark and on a light taskbar
                    use trayhawk::config::Look;
                    use trayhawk::pace::IconColor::{Gray, Green, Orange, Red};
                    for (name, under, look) in [
                        ("tray-row-dark.bmp", 0x1C_1C1C, Look::Classic),
                        ("tray-row-light.bmp", 0xF3_F3F3, Look::Classic),
                        ("tray-row-dark-bold.bmp", 0x1C_1C1C, Look::Bold),
                        ("tray-row-light-bold.bmp", 0xF3_F3F3, Look::Bold),
                    ] {
                        let icons = [(41.0, Green), (88.0, Orange), (97.0, Red), (63.0, Gray)]
                            .map(|(p, c)| (p, trayhawk::tray_icon::paint(c, look, under > 0x80_0000)));
                        let (px, w, h) = trayhawk::tray_icon::row(96, 32, &icons, under);
                        draw::save_bmp(&dir.join(name), &px, w, h)?;
                    }
                    Ok(())
                })
        };
        match written {
            Ok(()) => println!("Tray icons {}", out.display()),
            Err(e) => {
                eprintln!("Cannot write the tray icons: {e}");
                std::process::exit(1);
            }
        }
        return;
    }
    if args.iter().any(|a| a == "--benchmark") {
        // what one one-second round costs (accounts, sessions, timeline of the selected session) without drawing
        ffi::attach_parent_console();
        use trayhawk::data::*;
        let config_path = value(&args, "--config").map(PathBuf::from).or_else(config::default_path);
        let (cfg, cfg_error) = config_path.as_deref().map(config::load).unwrap_or_default();
        if let Some(e) = cfg_error {
            println!("settings error, using defaults: {e}");
        }
        let env_dir = |name: &str| std::env::var_os(name).filter(|v| !v.is_empty()).map(PathBuf::from);
        let accounts =
            trayhawk::accounts::find_accounts(env_dir("USERPROFILE").as_deref(), env_dir("CLAUDE_CONFIG_DIR").as_deref(), &cfg, &mut Default::default());
        if cfg.show_costs {
            // tokens and API-equivalent cost of this month: the first round reads every transcript of the month, the next
            // one only checks lengths
            use trayhawk::costs::{format_tokens, CostScanner};
            let dirs: Vec<(PathBuf, bool)> = accounts.iter().map(|a| (a.dir.clone(), a.is_api() || cfg.show_account_cost)).collect();
            let mut costs = CostScanner::default();
            let start = std::time::Instant::now();
            costs.scan_accounts(&dirs, now());
            let first = start.elapsed();
            let stats = costs.stats;
            let start = std::time::Instant::now();
            costs.scan_accounts(&dirs, now());
            let next = start.elapsed();
            // a minute later every project folder is listed again
            let start = std::time::Instant::now();
            costs.scan_accounts(&dirs, now() + 61);
            let full = start.elapsed();
            println!(
                "costs: first round {:?} ({} transcripts, {:.1} MB read, {} usage lines), next round {:?}, round listing every project {:?}",
                first,
                stats.files,
                stats.bytes_read as f64 / 1e6,
                stats.records,
                next,
                full
            );
            let report = costs.report();
            for a in &accounts {
                if let Some(c) = report.get(&a.dir).filter(|c| c.month_counted) {
                    let m = &c.month;
                    let unpriced = if m.unpriced.is_empty() { String::new() } else { format!(", no price: {}", m.unpriced.join(", ")) };
                    println!(
                        "  {} ({}): this month {:.2} USD, {} requests, in {} out {} cache write {} cache read {}{}",
                        a.name,
                        a.dir_name(),
                        m.usd,
                        m.requests,
                        format_tokens(m.usage.input),
                        format_tokens(m.usage.output),
                        format_tokens(m.usage.cache_write()),
                        format_tokens(m.usage.cache_read),
                        unpriced
                    );
                }
            }
        }
        let mut scanner = Scanner::default();
        scanner.set_title_pattern(cfg.title_pattern.as_deref());
        let (sessions, _) = scanner.sessions(&accounts, now());
        let mut timeline = sessions.first().map(|s| Timeline::new(&s.path));
        let start = std::time::Instant::now();
        if let (Some(t), Some(s)) = (timeline.as_mut(), sessions.first()) {
            t.refresh(&s.agents);
        }
        let first_load = start.elapsed();
        let rounds = 20;
        let start = std::time::Instant::now();
        let mut scan_time = std::time::Duration::ZERO;
        for _ in 0..rounds {
            let scan_start = std::time::Instant::now();
            let (sessions, _) = scanner.sessions(&accounts, now());
            scan_time += scan_start.elapsed();
            if let (Some(t), Some(s)) = (timeline.as_mut(), sessions.first()) {
                t.refresh_changed(&s.agents, &|p| scanner.may_have_changed(p));
            }
        }
        let round = start.elapsed() / rounds;
        println!("session scan {:?} per round, the selected session has {} agents", scan_time / rounds, sessions.first().map(|s| s.agents.len()).unwrap_or(0));
        // thumbnails: at most 20 images from the newest session that has any (decoding runs off the window thread, here only the time)
        use trayhawk::thumbnails::{self, Origin, WicFactory};
        let mut images: Vec<ImageRef> = Vec::new();
        let mut from_session = String::new();
        for s in sessions.iter().take(15) {
            let mut t = Timeline::new(&s.path);
            t.refresh(&s.agents);
            let found: Vec<ImageRef> = t.rows.iter().filter_map(|x| x.step.image.clone()).collect();
            if !found.is_empty() {
                from_session = s.title.clone();
                images = found.into_iter().rev().take(20).collect();
                break;
            }
        }
        if let (false, Some(factory)) = (images.is_empty(), WicFactory::new()) {
            let start = std::time::Instant::now();
            let (mut from_transcript, mut decoded, mut bytes) = (0, 0, 0usize);
            for image in &images {
                if let Ok(loaded) = thumbnails::load(image) {
                    from_transcript += (loaded.origin == Origin::Transcript) as usize;
                    if let Ok(thumb) = factory.decode(&loaded.data, 360, 240) {
                        decoded += 1;
                        bytes += thumb.byte_size();
                    }
                }
            }
            let total = start.elapsed();
            println!(
                "thumbnails ({from_session}): {} images, {decoded} decoded, {from_transcript} from the transcript, total {:?}, average {:?} per image, thumbnail memory {} kB",
                images.len(),
                total,
                total / images.len() as u32,
                bytes / 1000
            );
        } else {
            println!("thumbnails: no image in the last 15 sessions");
        }
        println!(
            "accounts {}, sessions in 3 days {}, first timeline load {:?}, one round {:?} (once per second = {:.2} % of one core)",
            accounts.len(),
            sessions.len(),
            first_load,
            round,
            round.as_secs_f64() * 100.0
        );
        return;
    }
    let snapshot = value(&args, "--snapshot").map(PathBuf::from);
    let test = snapshot.is_some();
    if test {
        ffi::attach_parent_console();
    }
    // hidden test switch, only with --snapshot: pretend Windows 10 (no Segoe UI Variable, no Segoe Fluent Icons)
    draw::font_families(test && args.iter().any(|a| a == "--win10-fonts"));
    // --demo: made-up accounts in %TEMP%\TrayHawk\demo-<pid>, deleted at the end; nothing real is read
    let demo_env = if args.iter().any(|a| a == "--demo") {
        // snapshots: a fixed time (TRAYHAWK_NOW or 7 Dec 2026 19:00 UTC) plus 4 s per GIF frame
        let frame = if test { value(&args, "--demo-frame").and_then(|v| v.parse::<u32>().ok()).map(|k| k.min(demo::MAX_FRAME)) } else { None };
        let now = if test {
            let base = std::env::var("TRAYHAWK_NOW").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(demo::DEMO_NOW);
            let t = base + demo::FRAME_S * frame.unwrap_or(0) as i64;
            trayhawk::data::set_now(t);
            t
        } else {
            trayhawk::data::now()
        };
        let temp = std::env::temp_dir();
        demo::prune_old(&temp, std::time::SystemTime::now());
        match demo::prepare(&temp, std::process::id(), now, frame) {
            Ok(env) => Some(env),
            Err(e) => {
                if test {
                    eprintln!("Cannot write the demo: {e}");
                }
                std::process::exit(1);
            }
        }
    } else {
        None
    };
    let options = window::Options {
        snapshot,
        width: value(&args, "--width").and_then(|v| v.parse().ok()).unwrap_or(1240),
        height: value(&args, "--height").and_then(|v| v.parse().ok()).unwrap_or(820),
        // hidden: only with --snapshot (drawn at 1 to 3 times the size, whatever the scale of the screen)
        snapshot_scale: if test { value(&args, "--snapshot-scale").and_then(|v| v.parse().ok()) } else { None },
        dark: if args.iter().any(|a| a == "--dark") {
            Some(true)
        } else if args.iter().any(|a| a == "--light") {
            Some(false)
        } else {
            None
        },
        look: value(&args, "--look").and_then(|v| config::Look::ALL.into_iter().find(|l| l.name() == v)),
        session: value(&args, "--session"),
        row: value(&args, "--row"),
        tray_only: args.iter().any(|a| a == "--tray"),
        config: value(&args, "--config").map(PathBuf::from).or_else(config::default_path),
        lang: match value(&args, "--lang").as_deref() {
            Some("en") => Some(trayhawk::i18n::Lang::En),
            Some("sk") => Some(trayhawk::i18n::Lang::Sk),
            _ => None,
        },
        // hidden test switches, only with --snapshot: how the scrollbars look and where both panels are scrolled
        scrollbar: if test {
            match value(&args, "--snapshot-scrollbar").as_deref() {
                Some("rest") => Some(BarState::Rest),
                Some("hover") => Some(BarState::Hover),
                Some("drag") => Some(BarState::Drag),
                _ => None,
            }
        } else {
            None
        },
        scroll: if test { value(&args, "--snapshot-scroll").and_then(|v| v.parse().ok()) } else { None },
        demo: demo_env.clone(),
        // hidden: only together with --demo (the window checks it again)
        test_instance: demo_env.is_some() && args.iter().any(|a| a == "--test-instance"),
        // hidden: only with --snapshot (the search field open with this text)
        search: if test { value(&args, "--snapshot-search") } else { None },
        // hidden: only with --snapshot (the snapshot shows the settings window)
        settings: test && args.iter().any(|a| a == "--snapshot-settings"),
        // hidden: only with --snapshot (the settings button under the mouse, with its tooltip)
        settings_hover: test && args.iter().any(|a| a == "--snapshot-settings-hover"),
        // hidden: only with --snapshot (the settings window with a card dragged: "2,0" lifts the third card over the top)
        settings_drag: if test {
            value(&args, "--snapshot-settings-drag").and_then(|v| {
                let (a, b) = v.split_once(',')?;
                Some((a.trim().parse().ok()?, b.trim().parse().ok()?))
            })
        } else {
            None
        },
        // hidden: only with --snapshot (the settings window with the Add account panel open and this name typed)
        add_account: if test { value(&args, "--snapshot-add-account") } else { None },
        // hidden: only with --snapshot (the menu on the first account header, open)
        header_menu: test && args.iter().any(|a| a == "--snapshot-header-menu"),
        // hidden: only with --snapshot (the tray menu open, the tray tip text next to the picture)
        tray_menu: test && args.iter().any(|a| a == "--snapshot-tray-menu"),
        // hidden: only with --snapshot (the window while "Refresh limits now" runs; nothing is started)
        refreshing: test && args.iter().any(|a| a == "--snapshot-refreshing"),
    };
    if !test && demo_env.is_none() {
        // copies of opened images older than a week are deleted from %TEMP%\TrayHawk\images
        std::thread::spawn(|| trayhawk::thumbnails::prune_temp_images(&std::env::temp_dir(), trayhawk::thumbnails::TEMP_IMAGE_AGE));
    }
    if let (false, Some(env)) = (test, &demo_env) {
        // the interactive demo stays alive: a new step every 3 s
        demo::start_ticker(env);
    }
    let code = window::run(options);
    if let Some(env) = &demo_env {
        demo::stop_ticker();
        demo::cleanup(env);
    }
    std::process::exit(code);
}
