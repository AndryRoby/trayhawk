// Turning the messages of an account on and off: the hook `trayhawk-cli message` in its settings.json, for the end of a
// step and the end of a turn. It is asked for and undone on its own, with the same care as the limits: only after the
// user agreed, as inserted text, with a backup and a record for Undo.
use super::*;

/// The hook events after which a session takes a message.
pub const EVENTS: [&str; 3] = ["PostToolUse", "PostToolUseFailure", "Stop"];
const TIMEOUT_S: f64 = 10.0;

const MESSAGES: Part = Part { ours: is_message_handler, status_line: false };

/// A hook handler that hands over messages: its command is trayhawk-cli.exe and its first argument "message".
fn is_message_handler(h: &J) -> bool {
    let cmd = h.get("command").s().unwrap_or("").to_ascii_lowercase();
    (cmd.ends_with("\\trayhawk-cli.exe") || cmd.ends_with("/trayhawk-cli.exe")) && h.get("args").arr().first().and_then(J::s) == Some("message")
}

fn message_handler(cli: &Path) -> J {
    J::Obj(vec![
        ("type".into(), J::Str("command".into())),
        ("command".into(), J::Str(cli.to_string_lossy().into_owned())),
        ("args".into(), J::Arr(vec![J::Str("message".into())])),
        ("timeout".into(), J::Num(TIMEOUT_S)),
    ])
}

fn record(data: &Path, dir: &Path) -> PathBuf {
    data.join("setup").join(format!("{}-messages.json", fingerprint(dir)))
}

/// Whether the sessions of an account take messages while they work.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Takes {
    Yes,
    /// No hook, or not for every event, or its trayhawk-cli.exe is gone: turning it on helps.
    #[default]
    No,
    /// All hooks are switched off: turning ours on would change nothing.
    Off,
}

/// Looks into the settings of the account and, for a session that works in `cwd`, into those of its project.
pub fn takes(dir: &Path, cwd: Option<&Path>) -> Takes {
    let mut files = vec![dir.join(SETTINGS)];
    if let Some(p) = cwd.map(|c| c.join(".claude")) {
        files.extend([p.join(SETTINGS), p.join("settings.local.json")]);
    }
    let read = |p: &PathBuf| read_opt(p).ok().flatten().and_then(|b| String::from_utf8(b).ok()).and_then(|t| json::parse(json::strip_bom(&t)));
    let all: Vec<J> = files.iter().filter_map(read).collect();
    if all.iter().any(|v| v.get("disableAllHooks").is_true()) {
        return Takes::Off;
    }
    let there = |h: &J| is_message_handler(h) && h.get("command").s().is_some_and(|c| Path::new(c).is_file());
    let has = |e: &str| all.iter().flat_map(|v| v.get("hooks").get(e).arr()).flat_map(|g| g.get("hooks").arr()).any(there);
    if EVENTS.iter().all(|e| has(e)) {
        Takes::Yes
    } else {
        Takes::No
    }
}

/// Whether the account's own settings.json has anything of it (then it can be undone).
pub fn has_ours(dir: &Path) -> bool {
    read_opt(&dir.join(SETTINGS)).ok().flatten().is_some_and(|b| split_bom(&b).is_ok_and(|(_, t)| MESSAGES.in_text(t)))
}

/// What turning it on would write. Nothing is written here.
pub fn plan(dir: &Path, cli: &Path) -> Result<Plan, SetupError> {
    let settings = settings_path(dir)?;
    if !cli.is_file() {
        return Err(SetupError::NoCli);
    }
    let original = read_opt(&settings)?;
    let existed = original.is_some();
    let original = original.unwrap_or_default();
    let (bom, body) = split_bom(&original)?;
    let h = message_handler(cli);
    let group = || J::Obj(vec![("hooks".into(), J::Arr(vec![h.clone()]))]);
    let all_events = || J::Obj(EVENTS.iter().map(|e| (e.to_string(), J::Arr(vec![group()]))).collect());
    let mut plan = Plan {
        settings,
        existed,
        original: original.clone(),
        new_bytes: Vec::new(),
        changes: Vec::new(),
        already_on: false,
        status_line_before: None,
        hooks_existed: false,
        added_events: EVENTS.iter().map(|e| e.to_string()).collect(),
        status_command: String::new(),
    };
    let new_text = if body.trim().is_empty() {
        plan.changes.push(format!("create {SETTINGS} with the hook \"trayhawk-cli message\" for {}", EVENTS.join(", ")));
        format!("{bom}{}\n", json::write_pretty(&J::Obj(vec![("hooks".into(), all_events())]), "  ", 0, "\n"))
    } else {
        let (root, open, members, close) = root_members(body)?;
        let st = detect_style(body, &members);
        let mut edits = Vec::new();
        match members.iter().find(|m| m.key == "hooks") {
            None => {
                plan.changes.push(format!("add the hook \"trayhawk-cli message\" for {}", EVENTS.join(", ")));
                edits.push(append_members(open, close, &members, 1, &[("hooks".into(), all_events())], &st));
            }
            Some(m) => {
                plan.hooks_existed = true;
                plan.added_events.clear();
                if byte_at(body, m.value.start) != b'{' {
                    return Err(SetupError::NotAnObject("hooks"));
                }
                let (evs, ev_close) = json::object_members(body, m.value.start).ok_or(SetupError::InvalidJson)?;
                let mut hooks_new = Vec::new();
                for e in EVENTS {
                    let Some(x) = evs.iter().find(|x| x.key == e) else {
                        plan.added_events.push(e.into());
                        plan.changes.push(format!("add the hook \"trayhawk-cli message\" for {e}"));
                        hooks_new.push((e.to_string(), J::Arr(vec![group()])));
                        continue;
                    };
                    if byte_at(body, x.value.start) != b'[' {
                        return Err(SetupError::NotAnObject("a hook event"));
                    }
                    let (items, a_close) = json::array_items(body, x.value.start).ok_or(SetupError::InvalidJson)?;
                    if !root.get("hooks").get(e).arr().iter().any(|g| MESSAGES.in_group(g)) {
                        plan.changes.push(format!("add the hook \"trayhawk-cli message\" after your hooks for {e}"));
                        edits.push(append_items(x.value.start, a_close, &items, 3, &[group()], &st));
                        continue;
                    }
                    // ours already: one that points to a trayhawk-cli.exe elsewhere is replaced in place
                    for s in handlers(body, &items)? {
                        let hv = json::parse(&body[s.start..s.end]).ok_or(SetupError::InvalidJson)?;
                        if is_message_handler(&hv) && !hv.get("command").s().is_some_and(|c| same_path(c, cli)) {
                            edits.push(Edit { start: s.start, end: s.end, text: json::write_pretty(&h, &st.unit, 5, st.nl) });
                            plan.changes.push(format!("point the hook \"trayhawk-cli message\" for {e} to this trayhawk-cli.exe"));
                        }
                    }
                }
                if !hooks_new.is_empty() {
                    edits.push(append_members(m.value.start, ev_close, &evs, 2, &hooks_new, &st));
                }
            }
        }
        plan.already_on = edits.is_empty();
        format!("{bom}{}", apply_edits(body, edits))
    };
    plan.new_bytes = new_text.into_bytes();
    if !plan.already_on {
        verify(body, &plan, cli)?;
    }
    Ok(plan)
}

/// The places of the hook handlers in the groups of an event.
fn handlers(body: &str, groups: &[Span]) -> Result<Vec<Span>, SetupError> {
    let mut out = Vec::new();
    for g in groups {
        let Some((gm, _)) = json::object_members(body, g.start) else { continue };
        if let Some(hm) = gm.iter().find(|m| m.key == "hooks").filter(|m| byte_at(body, m.value.start) == b'[') {
            out.extend(json::array_items(body, hm.value.start).ok_or(SetupError::InvalidJson)?.0);
        }
    }
    Ok(out)
}

/// The check before writing: one handler of ours for every event, and without ours the text means what it meant before.
fn verify(old_body: &str, plan: &Plan, cli: &Path) -> Result<(), SetupError> {
    let bad = |s: &str| Err(SetupError::Verify(s.to_string()));
    let (_, new_body) = split_bom(&plan.new_bytes)?;
    let new = json::parse(new_body).ok_or_else(|| SetupError::Verify("the new text is not valid JSON".into()))?;
    for e in EVENTS {
        let ours: Vec<&J> = new.get("hooks").get(e).arr().iter().flat_map(|g| g.get("hooks").arr()).filter(|h| is_message_handler(h)).collect();
        if ours.len() != 1 || !ours[0].get("command").s().is_some_and(|c| same_path(c, cli)) {
            return bad("an event does not have exactly one TrayHawk message hook");
        }
    }
    let without = |t: &str| -> Result<J, SetupError> {
        let left = plan_remove(t, &MESSAGES, None)?;
        json::parse(left.as_deref().unwrap_or(t)).map(meaning).ok_or(SetupError::InvalidJson)
    };
    let old = if old_body.trim().is_empty() { J::Obj(Vec::new()) } else { without(old_body)? };
    if without(new_body)? != old {
        return bad("something else changed");
    }
    Ok(())
}

/// Settings without empty lists of hooks, which mean nothing.
fn meaning(v: J) -> J {
    let J::Obj(m) = v else { return v };
    let keep = |(k, v): (String, J)| match v {
        J::Obj(evs) if k == "hooks" => {
            let evs: Vec<_> = evs.into_iter().filter(|(_, e)| !matches!(e, J::Arr(a) if a.is_empty())).collect();
            (!evs.is_empty()).then_some((k, J::Obj(evs)))
        }
        v => Some((k, v)),
    };
    J::Obj(m.into_iter().filter_map(keep).collect())
}

/// Turns on exactly the plan the user agreed to; when settings.json changed meanwhile, nothing is written.
pub fn enable_planned(dir: &Path, cli: &Path, data: &Path, now: i64, consented: &Plan) -> Result<EnableOutcome, SetupError> {
    // the shell does not matter: Claude Code starts this hook without one
    let write = Turn { dir, cli, shell: ShellKind::PowerShell, data, now, consented: Some(consented), before_replace: &|| {} };
    enable_inner(&write, &MESSAGES, &record(data, dir), plan(dir, cli)?)
}

/// Undo: the exact old bytes when settings.json did not change since, otherwise only our hooks are removed.
pub fn undo(dir: &Path, data: &Path) -> Result<UndoOutcome, SetupError> {
    undo_inner(dir, &MESSAGES, &record(data, dir), true)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Case {
        root: PathBuf,
        dir: PathBuf,
        cli: PathBuf,
        data: PathBuf,
    }

    impl Case {
        fn new(name: &str, settings: Option<&str>) -> Case {
            let root = std::env::temp_dir().join("trayhawk").join(format!("setup-messages-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            let (dir, cli) = (root.join("claude"), root.join("bin").join("trayhawk-cli.exe"));
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::create_dir_all(cli.parent().unwrap()).unwrap();
            std::fs::write(&cli, "x").unwrap();
            if let Some(s) = settings {
                std::fs::write(dir.join(SETTINGS), s).unwrap();
            }
            Case { data: root.join("data"), root, dir, cli }
        }
        fn text(&self) -> String {
            std::fs::read_to_string(self.dir.join(SETTINGS)).unwrap_or_default()
        }
        fn on(&self) -> Result<EnableOutcome, SetupError> {
            let p = plan(&self.dir, &self.cli)?;
            enable_planned(&self.dir, &self.cli, &self.data, 1_796_670_000, &p)
        }
    }

    impl Drop for Case {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    const FIXTURES: [&str; 6] = [
        "{}",
        "{\n    \"model\": \"opus\",\n    \"hooks\": {}\n}\n",
        "{\r\n\t\"hooks\": {\r\n\t\t\"Stop\": [],\r\n\t\t\"PreToolUse\": [{ \"hooks\": [{ \"type\": \"command\", \"command\": \"x\" }] }]\r\n\t},\r\n\t\"z\": 1\r\n}",
        include_str!("../../tests/fixtures/settings-basic.json"),
        include_str!("../../tests/fixtures/settings-user-hooks.json"),
        include_str!("../../tests/fixtures/settings-statusline.json"),
    ];

    #[test]
    fn on_and_undo_bring_every_file_back() {
        let missing = Case::new("missing", None);
        assert_eq!((takes(&missing.dir, None), has_ours(&missing.dir)), (Takes::No, false));
        assert_eq!(missing.on(), Ok(EnableOutcome::Enabled { backup: None }));
        assert_eq!((takes(&missing.dir, None), has_ours(&missing.dir)), (Takes::Yes, true));
        assert_eq!(undo(&missing.dir, &missing.data), Ok(UndoOutcome::RestoredExact));
        assert!(!missing.dir.join(SETTINGS).exists());
        for (i, f) in FIXTURES.iter().enumerate() {
            let c = Case::new(&format!("f{i}"), Some(f));
            let Ok(EnableOutcome::Enabled { backup: Some(b) }) = c.on() else { panic!("{f}") };
            assert_eq!(std::fs::read_to_string(b).unwrap(), *f, "the backup");
            assert_eq!(takes(&c.dir, None), Takes::Yes, "{}", c.text());
            assert_eq!(c.on(), Ok(EnableOutcome::AlreadyOn));
            assert_eq!(undo(&c.dir, &c.data), Ok(UndoOutcome::RestoredExact));
            assert_eq!(c.text(), *f);
            assert_eq!(undo(&c.dir, &c.data), Ok(UndoOutcome::NothingToUndo));
        }
    }

    /// The limits and the messages stand in the same file and are undone in any order, also after an edit of the user.
    #[test]
    fn limits_and_messages_leave_each_other_alone() {
        for first_messages in [true, false] {
            for (k, f) in FIXTURES.iter().enumerate() {
                let c = Case::new(&format!("both-{first_messages}-{k}"), Some(f));
                let limits = || enable(&c.dir, &c.cli, ShellKind::Bash, &c.data, 1_796_670_000).unwrap();
                let on = |s: SetupStatus| s == SetupStatus::On;
                let status = || status_with(&c.dir, ShellKind::Bash, Some(&c.cli));
                if first_messages {
                    c.on().unwrap();
                    limits();
                } else {
                    limits();
                    c.on().unwrap();
                }
                assert!(on(status()) && takes(&c.dir, None) == Takes::Yes, "{}", c.text());
                // the one that was turned on first goes first
                if first_messages {
                    undo(&c.dir, &c.data).unwrap();
                    assert!(on(status()) && !has_ours(&c.dir), "{}", c.text());
                    super::super::undo(&c.dir, &c.data).unwrap();
                } else {
                    super::super::undo(&c.dir, &c.data).unwrap();
                    assert!(!status().has_ours() && takes(&c.dir, None) == Takes::Yes, "{}", c.text());
                    undo(&c.dir, &c.data).unwrap();
                }
                assert!(!status().has_ours() && !has_ours(&c.dir));
                assert_eq!(meaning(json::parse(&c.text()).unwrap()), meaning(json::parse(f).unwrap()), "{}", c.text());
            }
        }
    }

    #[test]
    fn what_the_user_changed_since_stays() {
        let c = Case::new("edit", Some(FIXTURES[4]));
        c.on().unwrap();
        std::fs::write(c.dir.join(SETTINGS), c.text().replacen('{', "{ \"mine\": true,", 1)).unwrap();
        assert_eq!(undo(&c.dir, &c.data), Ok(UndoOutcome::RemovedOurs));
        let v = json::parse(&c.text()).unwrap();
        assert!(v.get("mine").is_true() && !has_ours(&c.dir));
        // a plan made before a change is not written
        let p = plan(&c.dir, &c.cli).unwrap();
        std::fs::write(c.dir.join(SETTINGS), "{\"a\":1}").unwrap();
        assert_eq!(enable_planned(&c.dir, &c.cli, &c.data, 1, &p), Err(SetupError::ChangedMeanwhile));
        assert_eq!(c.text(), "{\"a\":1}");
        for bad in ["{ // c\n}", "[]", "{\"hooks\": []}", "{\"hooks\": {\"Stop\": 1}}"] {
            std::fs::write(c.dir.join(SETTINGS), bad).unwrap();
            assert!(plan(&c.dir, &c.cli).is_err() && c.text() == bad, "{bad}");
        }
    }

    #[test]
    fn takes_tells_the_truth() {
        let c = Case::new("takes", Some("{}"));
        c.on().unwrap();
        // one event taken out by hand
        let whole = c.text();
        std::fs::write(c.dir.join(SETTINGS), whole.replace("PostToolUseFailure", "Other")).unwrap();
        assert_eq!((takes(&c.dir, None), has_ours(&c.dir)), (Takes::No, true));
        std::fs::write(c.dir.join(SETTINGS), whole.replacen('{', "{\"disableAllHooks\": true,", 1)).unwrap();
        assert_eq!(takes(&c.dir, None), Takes::Off);
        // the hook of a project, for a session that works there
        let project = c.root.join("project");
        std::fs::create_dir_all(project.join(".claude")).unwrap();
        std::fs::write(project.join(".claude").join(SETTINGS), &whole).unwrap();
        std::fs::write(c.dir.join(SETTINGS), "{}").unwrap();
        assert_eq!((takes(&c.dir, None), takes(&c.dir, Some(&project))), (Takes::No, Takes::Yes));
        // the program the hook names is gone; turning it on again points it to the one here
        std::fs::write(c.dir.join(SETTINGS), whole.replace("\\\\bin\\\\", "\\\\old\\\\")).unwrap();
        assert_eq!(takes(&c.dir, None), Takes::No);
        c.on().unwrap();
        assert_eq!((takes(&c.dir, None), c.text()), (Takes::Yes, whole));
    }
}
