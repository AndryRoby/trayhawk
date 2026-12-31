// Translations: every text the window, the balloons and the step descriptions show, in English and Slovak.
// Nothing outside this file contains a Slovak string. A key exists in both languages by construction (one table row
// holds both), so the compiler guards that none is missing; the tests guard that none is empty.
//
// The current language is a process-wide setting (`set_lang`, `lang`) chosen at start and when the settings change.
// Functions with the suffix `_in` take the language as a parameter. Tests run side by side in one process: there every
// thread has a language of its own, so a test that switches it does not switch it under another one.
use crate::config::LangSetting;
use crate::data::LocalTime;
use std::sync::atomic::{AtomicU8, Ordering};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Lang {
    En,
    Sk,
}

#[cfg(not(test))]
static LANG: AtomicU8 = AtomicU8::new(0);

#[cfg(test)]
thread_local! {
    static LANG: AtomicU8 = const { AtomicU8::new(0) };
}

#[cfg(not(test))]
fn with_lang<T>(f: impl FnOnce(&AtomicU8) -> T) -> T {
    f(&LANG)
}

#[cfg(test)]
fn with_lang<T>(f: impl FnOnce(&AtomicU8) -> T) -> T {
    LANG.with(f)
}

pub fn set_lang(l: Lang) {
    with_lang(|x| x.store(if l == Lang::Sk { 1 } else { 0 }, Ordering::Relaxed));
}

pub fn lang() -> Lang {
    if with_lang(|x| x.load(Ordering::Relaxed)) == 1 {
        Lang::Sk
    } else {
        Lang::En
    }
}

/// Windows language id to our language: any Slovak variant (primary language 0x1B) is Slovak, everything else English.
pub fn lang_from_langid(id: u16) -> Lang {
    if id & 0x3FF == 0x1B {
        Lang::Sk
    } else {
        Lang::En
    }
}

/// Display language of Windows for the current user.
pub fn system_lang() -> Lang {
    lang_from_langid(unsafe { crate::ffi::GetUserDefaultUILanguage() })
}

/// Language for a `language` setting: "auto" follows Windows.
pub fn resolve(setting: LangSetting) -> Lang {
    match setting {
        LangSetting::Auto => system_lang(),
        LangSetting::En => Lang::En,
        LangSetting::Sk => Lang::Sk,
    }
}

// One row per text: the key, the English text and the Slovak text. `{}` is replaced by an argument (see `tf`).
macro_rules! table {
    ($($name:ident => ($en:expr, $sk:expr),)*) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum Key { $($name),* }

        pub const ALL_KEYS: &[Key] = &[$(Key::$name),*];

        pub fn t(lang: Lang, key: Key) -> &'static str {
            let (en, sk): (&'static str, &'static str) = match key { $(Key::$name => ($en, $sk)),* };
            match lang {
                Lang::En => en,
                Lang::Sk => sk,
            }
        }

        /// Name of a key (for test messages).
        pub fn key_name(key: Key) -> &'static str {
            match key { $(Key::$name => stringify!($name)),* }
        }
    };
}

table! {
    // --- Step descriptions ({} = the detail) ---
    StepPrompt => ("Prompt: {}", "Zadanie: {}"),
    StepCommand => ("Command: {}", "Príkaz: {}"),
    StepReads => ("Reads: {}", "Číta: {}"),
    StepWrites => ("Writes: {}", "Píše súbor: {}"),
    StepEdits => ("Edits: {}", "Upravuje: {}"),
    StepSearchesFiles => ("Searches files: {}", "Hľadá v súboroch: {}"),
    StepFindsFiles => ("Finds files: {}", "Hľadá súbory: {}"),
    StepStartsAgent => ("Starts agent: {}", "Spúšťa agenta: {}"),
    StepStartsWorkflow => ("Starts workflow", "Spúšťa workflow (viac agentov naraz)"),
    StepLoadsSkill => ("Loads skill: {}", "Načítava postup (skill): {}"),
    StepWebSearch => ("Web search: {}", "Hľadá na webe: {}"),
    StepReadsPage => ("Reads page: {}", "Číta stránku: {}"),
    StepReturnsResult => ("Returns result", "Odovzdáva výsledok"),
    StepUpdatesTodos => ("Updates to-do list", "Aktualizuje zoznam úloh"),
    StepLoadsTools => ("Loads tools", "Načítava nástroje"),
    StepTool => ("Tool {}", "Nástroj {}"),
    StepThinking => ("thinking…", "premýšľa…"),
    StepError => ("error: {}", "chyba: {}"),
    AgentFallback => ("agent {}", "agent {}"),

    // --- Session titles, times, balloons ---
    TitleNoPrompt => ("(no prompt)", "(bez zadania)"),
    Continued => ("Continued", "Pokračovanie"),
    TitleContinued => ("Continued: {}", "Pokračovanie: {}"),
    Yesterday => ("yesterday {}", "včera {}"),
    JustNow => ("just now", "práve teraz"),
    DurLessMin => ("< 1 min", "< 1 min"),
    DurMin => ("{} min", "{} min"),
    DurHourMin => ("{} h {} min", "{} h {} min"),
    DurDayHour => ("{} d {} h", "{} d {} h"),
    BalloonStarted => ("{} started: {}", "{} začal: {}"),
    BalloonFinished => ("{} finished: {} ({})", "{} dokončil: {} ({})"),
    BalloonWaitingApproval => ("{}: {} is waiting for approval", "{}: {} čaká na schválenie"),
    BalloonWaitingReply => ("{}: {} is waiting for your reply", "{}: {} čaká na odpoveď"),
    TipWaiting => ("TrayHawk: {} waiting", "TrayHawk: {} čaká"),
    AccountDefault => ("default", "predvolený"),
    Agent1 => ("{} agent", "{} agent"),
    AgentsFew => ("{} agents", "{} agenti"),
    AgentsMany => ("{} agents", "{} agentov"),

    // --- Window ---
    AppName => ("TrayHawk", "TrayHawk"),
    NoSessionsDays => ("No sessions in {} days", "Žiadna relácia za {} dni"),
    RunningSince => ("running · since {} · {}", "beží · od {} · {}"),
    TimeRange => ("{} to {} · {}", "{} až {} · {}"),
    ShowTen => ("Show 10", "Ukázať 10"),
    ShowAll => ("Show all ({})", "Ukázať všetky ({})"),
    ShowLess => ("Less", "Menej"),
    IdleAccounts => ("Accounts without sessions: {}", "Účty bez relácií: {}"),
    Repeated => ("{}, {}\u{d7}, since {}", "{}, {}\u{d7}, od {}"),
    LastSeen => ("last {}", "naposledy {}"),
    NoSession => ("no session", "bez relácie"),
    PickSession => ("Select a session on the left.", "Vyber reláciu vľavo."),
    // --- Search (Ctrl+F) ---
    SearchPlaceholder => ("Search names and steps", "Hľadať v názvoch a krokoch"),
    SearchTip => ("Search (Ctrl+F)", "Hľadať (Ctrl+F)"),
    SearchInSteps => ("In the steps", "V krokoch"),
    SearchNothing => (
        "\u{201c}{}\u{201d} is in no session name of the last {} days and in no step of the last {} days.",
        "\u{201e}{}\u{201c} nie je v názve žiadnej relácie za posledných {} dní ani v krokoch za posledné {} dni."
    ),
    SearchCount => ("{} of {}", "{} z {}"),
    SearchNone => ("No match", "Nič sa nenašlo"),
    SearchSessions => ("{} sessions", "relácie: {}"),
    SearchSearching => ("Searching…", "Hľadám…"),
    NoteHint => ("Write to this session (Enter)", "Napíš tejto relácii (Enter)"),
    NoteHintFile => ("Write to this session. It runs in the Claude app, the message goes to {}", "Napíš tejto relácii. Beží v appke Claude, správa pôjde do súboru {}"),
    NoteWaiting => ("waits for the next step", "čaká na najbližší krok"),
    NoteWaitingIdle => ("waits: the session stands still now and takes it once it works again", "čaká: relácia teraz stojí, správu dostane, keď bude znova pracovať"),
    NoteWaitingApp => (
        "waits: the session is open in the Claude app and cannot be interrupted from here, it takes the message after its next step",
        "čaká: relácia je otvorená v appke Claude a odtiaľto sa prerušiť nedá, správu dostane po najbližšom kroku"
    ),
    NoteWaitingTerminal => (
        "waits: the session is open in a terminal and cannot be interrupted from here, it takes the message after its next step",
        "čaká: relácia je otvorená v termináli a odtiaľto sa prerušiť nedá, správu dostane po najbližšom kroku"
    ),
    NoteWaitingOther => (
        "waits: another program holds the session, so it cannot be interrupted from here, it takes the message after its next step",
        "čaká: reláciu drží iný program, preto sa odtiaľto prerušiť nedá, správu dostane po najbližšom kroku"
    ),
    NoteWaitingFixed => (
        "waits: the session was started with an option that cannot be given again, so it is not interrupted, it takes the message after its next step",
        "čaká: relácia beží s voľbou, s ktorou sa nedá pokračovať, preto sa neprerušuje, správu dostane po najbližšom kroku"
    ),
    NoteNoHook => (
        "this account does not take messages while it works: it comes only when the session has ended",
        "tento účet správy počas práce neprijíma: príde, až keď relácia skončí"
    ),
    NoteNoHookOpen => (
        "this account does not take messages while it works: it comes only when the session has been closed",
        "tento účet správy počas práce neprijíma: príde, až keď sa relácia zatvorí"
    ),
    NoteUnknown => ("waits: it cannot be told whether the session runs", "čaká: nedá sa zistiť, či relácia beží"),
    NoteTrouble => ("could not be interrupted ({}); {}", "prerušiť sa nepodarilo ({}); {}"),
    NoteUnreadable => ("its process cannot be read", "jej proces sa nedá prečítať"),
    NoteUnfit => ("it was started with {}, which cannot be given again", "beží s voľbou {}, s ktorou sa nedá pokračovať"),
    NoteHeldElse => ("it cannot be ruled out that another Claude Code runs it too", "nedá sa vylúčiť, že ju má aj iný Claude Code"),
    NoteStands => (
        "the session was stopped and could not be started again ({}). Write to it once more, that wakes it",
        "relácia stojí, po prerušení sa ju nepodarilo znova spustiť ({}). Napíš jej ešte raz, tým sa zobudí"
    ),
    NoteInterrupting => ("interrupts the session, stops its step and its agents", "prerušuje reláciu, zastavuje jej krok aj agentov"),
    NoteNowStops => (
        "Send now: stops the running step and the agents at work.",
        "Poslať hneď: zastaví rozbehnutý krok aj agentov, ktorí práve pracujú."
    ),
    NoteNowStopsMany => (
        "Send now: stops the running step and the agents at work ({}).",
        "Poslať hneď: zastaví rozbehnutý krok aj agentov, ktorí práve pracujú ({})."
    ),
    NoteSendNow => ("Send now", "Poslať hneď"),
    NoteCancel => ("Cancel", "Zrušiť"),
    NoteTurnOn => ("Turn on messages…", "Zapnúť správy…"),
    NoteWaking => ("wakes the session", "budí reláciu"),
    NoteRead => ("read at {}", "prečítala o {}"),
    NoteFiled => ("written to {} at {}", "zapísaná do {} o {}"),
    NoteFailed => ("not delivered: {}", "nedoručená: {}"),
    NoteUnsure => ("nobody knows whether it arrived", "neisté, či došla"),
    NoteNoClaude => ("claude.exe was not found on this computer", "claude.exe sa na tomto počítači nenašiel"),
    NoteNoSession => ("the session is not there any more", "relácia už neexistuje"),
    NoteNoFolder => ("the folder the session worked in is not there any more", "priečinok, v ktorom relácia pracovala, už neexistuje"),
    NoteEnded => ("claude ended with code {}", "claude skončil s kódom {}"),
    NoteNoAnswer => ("the session ended before it answered", "relácia skončila skôr, než odpovedala"),
    NoteTooOld => ("the session did not take it in 12 hours", "relácia si ju 12 hodín nevzala"),
    StepsLoading => ("Loading older steps…", "Načítavam staršie kroky…"),
    StepsFirst => ("Loading steps…", "Načítavam kroky…"),
    StepsCut => ("the oldest steps are left out", "najstaršie kroky vynechané"),
    NoSteps => ("No steps yet.", "Zatiaľ žiadne kroky."),
    AgentHeader => ("agent: {}", "agent: {}"),
    Running => ("running", "beží"),
    WaitingApproval => ("waiting for approval", "čaká na schválenie"),
    WaitingReply => ("waiting for your reply", "čaká na odpoveď"),
    DoneAt => ("done {}", "hotovo {}"),
    SinceAt => ("since {}", "od {}"),
    ScrollPaused => ("scrolling paused (End = jump to end)", "posúvanie zastavené (End = na koniec)"),
    ImgMissing => ("image is no longer on disk", "obrázok už nie je na disku"),
    ImgUnreadable => ("image cannot be read", "obrázok sa nedá načítať"),
    ImgTooLarge => ("image is too large to preview", "obrázok je príliš veľký na náhľad"),
    EmptyTitle => ("No Claude Code folders found", "Nenašiel som priečinky Claude Code"),
    EmptyHint => (
        "1. Start Claude Code and open a session. Its account and steps appear here.\n2. Optional: turn on the 5h and 7d limits and the waiting alerts in the tray menu (Enable limits and alerts).\n\nTrayHawk looks for %USERPROFILE%\\.claude* folders with a projects subfolder and CLAUDE_CONFIG_DIR. Add other folders in Settings.",
        "1. Spusti Claude Code a otvor reláciu. Jej účet a kroky sa ukážu tu.\n2. Voliteľne: využitie 5h a 7d a upozornenia na čakanie zapneš v ponuke ikony (Zapnúť sledovanie využitia a upozornenia).\n\nTrayHawk hľadá priečinky %USERPROFILE%\\.claude* s podpriečinkom projects a CLAUDE_CONFIG_DIR. Ďalšie priečinky pridáš v Nastaveniach."
    ),
    ConfigError => ("config.json error, using defaults: {}", "chyba v config.json, platia predvolené: {}"),
    DemoTitle => ("TrayHawk demo", "TrayHawk ukážka"),

    // --- Tray menu and consent ---
    MenuShow => ("Show", "Zobraziť"),
    MenuLook => ("Look", "Štýl"),
    MenuSettings => ("Settings", "Nastavenia"),
    MenuEnable => ("Enable limits and alerts", "Zapnúť sledovanie využitia a upozornenia"),
    MenuMessages => ("Messages to working sessions", "Správy pracujúcim reláciám"),
    MenuOpenConfig => ("Open config folder", "Otvoriť priečinok nastavení"),
    MenuQuit => ("Quit", "Ukončiť"),

    // --- Settings window ---
    SetAccounts => ("Account folders", "Priečinky účtov"),
    SetGeneral => ("General", "Všeobecné"),
    SetSubscription => ("Subscription", "Predplatné"),
    SetApi => ("API", "API"),
    SetWatch => ("Watch", "Sledovať"),
    SetBudget => ("USD / month", "USD mesačne"),
    SetHooksEnable => ("Enable limits and alerts", "Zapnúť využitie a upozornenia"),
    SetHooksUndo => ("Undo limits and alerts", "Vrátiť využitie a upozornenia"),
    SetAddPlaceholder => ("Paste a folder path, for example %USERPROFILE%\\.claude-work", "Vlož cestu k priečinku, napríklad %USERPROFILE%\\.claude-work"),
    SetAdd => ("Add", "Pridať"),
    SetBrowse => ("Browse…", "Vybrať…"),
    SetResetOrder => ("Reset to automatic", "Vrátiť automatické poradie"),
    SetOrderAuto => (
        "Ordered by last activity. Drag ≡ or press Alt+Up or Alt+Down to set your own order.",
        "Poradie podľa poslednej činnosti. Vlastné nastavíš ťahaním za ≡ alebo Alt+šípkou hore či dole."
    ),
    SetOrderManual => ("Your own order. Drag ≡ or press Alt+Up or Alt+Down to change it.", "Vlastné poradie. Zmeníš ho ťahaním za ≡ alebo Alt+šípkou hore či dole."),
    SetAddAccount => ("Add account…", "Pridať účet…"),
    MenuOpenClaude => ("Open Claude Code", "Otvoriť Claude Code"),
    MenuOpenFolder => ("Open folder", "Otvoriť priečinok"),
    MenuSettingsDots => ("Settings…", "Nastavenia…"),
    AddTitle => ("Add account", "Pridať účet"),
    AddPlaceholder => ("Short name, for example work", "Krátke meno, napríklad work"),
    AddFolder => ("Folder: {}", "Priečinok: {}"),
    AddLogin => (
        "In Claude Code type /login and sign in with the other account. TrayHawk never sees your password or token.",
        "V Claude Code napíš /login a prihlás sa druhým účtom. TrayHawk nikdy neuvidí heslo ani token."
    ),
    AddCreate => ("Create and open", "Založiť a otvoriť"),
    AddCancel => ("Cancel", "Zrušiť"),
    AddBadName => ("Use 1 to 30 letters, digits or hyphens, not at the start or end.", "Použi 1 až 30 písmen, číslic alebo spojovníkov, nie na začiatku ani na konci."),
    AddReserved => ("{} is a reserved name, choose another.", "{} je vyhradené meno, vyber iné."),
    AddExists => ("{} is already in TrayHawk.", "{} už v TrayHawku je."),
    AddFolderFailed => ("Could not create {}: {}", "Priečinok {} sa nepodarilo založiť: {}"),
    ClaudeNotFound => (
        "Claude Code was not found in PATH. Install it (https://code.claude.com/docs/en/setup), restart TrayHawk and try again.",
        "Claude Code sa v PATH nenašiel. Nainštaluj ho (https://code.claude.com/docs/en/setup), reštartuj TrayHawk a skús znova."
    ),
    LaunchFailed => ("The terminal could not be started: {}", "Terminál sa nepodarilo spustiť: {}"),
    NothingSaved => ("Nothing was saved.", "Nič sa neuložilo."),
    SetChangedOutside => (
        "config.json changed outside TrayHawk. The list was read again, nothing was saved.",
        "Súbor config.json sa zmenil mimo TrayHawku. Zoznam som načítal znova, nič sa neuložilo."
    ),
    NoSessionsYet => ("No sessions yet. Open Claude Code and type /login.", "Zatiaľ bez relácie. Otvor Claude Code a napíš /login."),
    SetLanguage => ("Language", "Jazyk"),
    SetAuto => ("Automatic", "Automaticky"),
    SetLangEnglish => ("English", "English"),
    SetLangSlovak => ("Slovak", "Slovenčina"),
    SetAppearance => ("Appearance", "Vzhľad"),
    SetLook => ("Look", "Štýl"),
    SetLookCalm => ("Calm", "Pokojný"),
    SetLookClassic => ("Classic", "Stredný"),
    SetLookBold => ("Bold", "Odvážny"),
    SetSystem => ("System", "Podľa systému"),
    SetLight => ("Light", "Svetlý"),
    SetDark => ("Dark", "Tmavý"),
    SetNotifications => ("Notifications", "Upozornenia"),
    SetNotifyWaiting => ("Waiting", "Čaká"),
    SetNotifyStarted => ("Started", "Začala"),
    SetNotifyFinished => ("Finished", "Skončila"),
    SetStartup => ("Start with Windows", "Spustiť s Windows"),
    SetStartupText => ("Start TrayHawk in the tray after sign-in", "Po prihlásení spustiť TrayHawk v lište"),
    SetSaved => ("Changes are saved at once.", "Zmeny sa ukladajú hneď."),
    SetOpenConfig => ("Open config.json", "Otvoriť config.json"),
    SetBadBudget => ("The budget must be a number, for example 20 or 12.5", "Rozpočet musí byť číslo, napríklad 20 alebo 12,5"),
    SetDemo => ("Demo: changes are not saved", "Ukážka: zmeny sa neukladajú"),
    SetRemoveAsk => ("Remove {} from TrayHawk? The folder itself stays.", "Odobrať {} z TrayHawku? Samotný priečinok ostane."),
    SetNoFile => ("There is no place for config.json (APPDATA is not set)", "Nemám kam uložiť config.json (chýba APPDATA)"),
    SetNotFolder => ("Not a folder: {}", "Toto nie je priečinok: {}"),
    MenuNoCli => ("trayhawk-cli.exe was not found next to trayhawk.exe", "Vedľa trayhawk.exe chýba trayhawk-cli.exe"),
    MenuDemo => ("Not available in the demo", "V ukážke to nejde"),
    MenuNoAccounts => ("No account folders found", "Nenašiel som žiadny priečinok účtu"),
    ConsentTitle => ("TrayHawk: enable limits and alerts", "TrayHawk: zapnúť sledovanie využitia a upozornenia"),
    ConsentBody => (
        "TrayHawk will change {}:\n{}\n{}It takes effect in new Claude Code sessions. Undo in this menu restores the file.\n\nChange the file now?",
        "TrayHawk zmení {}:\n{}\n{}Platí to v nových reláciách Claude Code. Vrátenie v tejto ponuke súbor obnoví.\n\nZmeniť súbor teraz?"
    ),
    ConsentBackup => ("A backup settings.json.trayhawk-backup-<time> is made in {} first.\n", "Najprv sa v {} vytvorí záloha settings.json.trayhawk-backup-<čas>.\n"),
    UndoBody => (
        "Limits and alerts are on for {}.\n\nUndo restores {} as it was. When you changed it since, only the TrayHawk entries are removed. Backups stay.\n\nUndo now?",
        "Sledovanie využitia a upozornenia sú zapnuté pre {}.\n\nVrátenie obnoví {} do pôvodného stavu. Ak si ho medzitým zmenil, odoberú sa len položky TrayHawk. Zálohy ostanú.\n\nVrátiť teraz?"
    ),
    UndoPartialBody => (
        "Limits and alerts are only partly on for {} (missing: {}).\n\nUndo removes the TrayHawk entries from {}, or restores the file as it was when nothing else changed. Backups stay. To turn everything on, use this menu again after Undo.\n\nUndo now?",
        "Sledovanie využitia a upozornenia sú pre {} zapnuté len čiastočne (chýba: {}).\n\nVrátenie odoberie položky TrayHawk z {}, alebo súbor obnoví do pôvodného stavu, ak sa nič iné nezmenilo. Zálohy ostanú. Ak chceš zapnúť všetko, po vrátení použi túto ponuku znova.\n\nVrátiť teraz?"
    ),
    MsgTitle => ("TrayHawk: messages to working sessions", "TrayHawk: správy pracujúcim reláciám"),
    MsgBody => (
        "Sessions of {} do not take messages while they work. TrayHawk can change {}:\n{}\n{}Its sessions then take a message after their next step; those that run usually notice the change by themselves. To undo it: Messages to working sessions in the tray menu.\n\nChange the file now?",
        "Relácie účtu {} správy počas práce neprijímajú. TrayHawk môže zmeniť {}:\n{}\n{}Relácie potom dostanú správu po najbližšom kroku; bežiace si zmenu zvyčajne všimnú samy. Vrátenie: Správy pracujúcim reláciám v ponuke ikony.\n\nZmeniť súbor teraz?"
    ),
    MsgUndoBody => (
        "Sessions of {} take messages while they work.\n\nUndo takes the TrayHawk message hook out of {}. A message then comes only when a session has ended. Backups stay.\n\nUndo now?",
        "Relácie účtu {} prijímajú správy počas práce.\n\nVrátenie odoberie háčik TrayHawku na správy z {}. Správa potom príde, až keď relácia skončí. Zálohy ostanú.\n\nVrátiť teraz?"
    ),
    MsgDone => ("{}: sessions take messages while they work", "{}: relácie prijímajú správy počas práce"),
    MsgUndone => ("{}: messages come only when a session has ended", "{}: správy prídu, až keď relácia skončí"),
    MenuPartial => ("{} (partly on)", "{} (čiastočne zapnuté)"),
    SetupDone => ("{}: limits and alerts are on in new Claude Code sessions", "{}: sledovanie využitia a upozornenia platí v nových reláciách Claude Code"),
    UndoDone => ("{}: limits and alerts are off, settings.json is restored", "{}: sledovanie využitia a upozornenia je vypnuté, settings.json je vrátený"),
    SetupNothing => ("{}: nothing to change", "{}: nie je čo meniť"),
    SetupFailed => ("Could not change {}:\n{}", "Nepodarilo sa zmeniť {}:\n{}"),

    // --- Limits and costs ---
    LimitAfterReset => ("after reset", "po resete"),
    LimitWeek => ("week", "týždeň"),
    SettingsTip => ("Settings (Ctrl+,)", "Nastavenia (Ctrl+,)"),
    LimitFiveHours => ("5 h", "5 h"),
    LimitResets => ("resets {}", "reset {}"),
    LimitMeasured => ("measured {} ago", "meranie pred {}"),
    LimitMeasuredNow => ("measured just now", "meranie práve teraz"),
    LimitsOff => ("Limits off. Turn them on in the tray menu: Enable limits and alerts", "Využitie sa nesleduje. V ponuke ikony: Zapnúť sledovanie využitia"),
    LimitsWaiting => (
        "No limits reported yet (API key, or before the first reply)",
        "Údaje o využití zatiaľ neprišli (kľúč API, alebo pred prvou odpoveďou)"
    ),
    // --- Pace and forecast of the limits (crate::pace) ---
    PaceUnit => ("{} pp/h", "{} b/h"),
    PaceDay => ("24 h {}", "24 h {}"),
    PaceThreeHours => ("3 h {}", "3 h {}"),
    PaceWeekAverage => ("week average {}", "priemer týždňa {}"),
    PaceWindowAverage => ("window average {}", "priemer okna {}"),
    PaceUnknown => ("pace not known yet", "tempo zatiaľ nevieme"),
    PaceLabel => ("pace: {}", "tempo: {}"),
    PaceLegend => ("pp/h = percentage points per hour", "b/h = percentuálne body za hodinu"),
    AtPaceDay => ("at the pace of the last 24 h", "pri tempe posledných 24 h"),
    AtPaceThreeHours => ("at the pace of the last 3 h", "pri tempe posledných 3 h"),
    AtPaceWeekAverage => ("at this week's average pace", "pri priemernom tempe tohto týždňa"),
    AtPaceWindowAverage => ("at the window's average pace", "pri priemernom tempe okna"),
    ForecastReaches => ("reaches 100% on {}, {} before reset", "dosiahne 100 % v {}, {} pred resetom"),
    ForecastLasts => ("lasts until reset (~{})", "vydrží do resetu (~{})"),
    ForecastIdle => ("nothing used since the last readings", "od posledných čítaní sa nemíňa"),
    ForecastSpent => ("limit used up", "limit je minutý"),
    ForecastAfterReset => ("reset passed, waiting for a new reading", "reset prebehol, čaká sa na nové čítanie"),
    ForecastLabel => ("forecast: {}", "odhad: {}"),
    BudgetToReset => ("budget to reset: {} to use exactly 100%", "rozpočet do resetu: {}, aby sa minulo presne 100 %"),
    ModelWeek => ("week {} {}", "týždeň {} {}"),
    LimitResetIn => ("(in {})", "(o {})"),
    TipOver85 => ("over 85%", "nad 85 %"),
    TipSpentUntil => ("used up until {}", "minutý do {}"),
    TipReaches => ("100% {}", "strop {}"),
    TipReset => ("reset {}", "reset {}"),
    TipLasts => ("lasts to {} (~{})", "vydrží do {} (~{})"),
    TipIdle => ("not used, reset {}", "nemíňa sa, reset {}"),
    TipRead => ("read {} ago", "čítané pred {}"),
    TipAfterReset => ("after reset, waiting for a new reading", "po resete, čaká na nové čítanie"),
    TipNoData => ("no data", "bez údajov"),
    MenuRefreshLimits => ("Refresh limits now", "Obnoviť využitie teraz"),
    RefreshFailed => ("Refreshing the limits failed: {}", "Obnovenie využitia zlyhalo: {}"),
    MenuRefreshRunning => ("Refreshing limits…", "Obnovujem využitie…"),
    LimitRefreshing => ("refreshing…", "obnovujem…"),
    RefreshNotFound => ("{} was not found (give a full path or a program in PATH)", "{} sa nenašiel (zadaj celú cestu alebo program v PATH)"),
    RefreshScript => ("{} is not a program; only a .exe or .com file runs without a shell", "{} nie je program; bez shellu sa spustí len súbor .exe alebo .com"),
    RefreshNetwork => ("{} is on a network path; only a program on this PC runs", "{} je na sieťovej ceste; spustí sa len program na tomto PC"),
    RefreshBadText => ("invalid character in the command", "neplatný znak v príkaze"),
    RefreshSpawn => ("the command could not be started: {}", "príkaz sa nepodarilo spustiť: {}"),
    RefreshNoJob => ("the command was not started: Windows did not give a job object to end it with", "príkaz sa nespustil: Windows nedal objekt úlohy, ktorým by sa dal ukončiť"),
    RefreshTimedOut => ("the command took too long and was stopped", "príkaz trval priveľa a bol zastavený"),
    RefreshExit => ("the command ended with exit code {}", "príkaz skončil s kódom {}"),
    SetUsage => ("Usage limits", "Využitie predplatného"),
    SetUsageHint => (
        "Compact: one forecast sentence under the week. Full: also the pace, the budget to the reset and model weeks.",
        "Stručne: jedna veta odhadu pod týždňom. Podrobne: aj tempo, rozpočet do resetu a týždne modelov."
    ),
    SetTrayIcon => ("Tray icon", "Ikona v lište"),
    SetTrayLogo => ("TrayHawk logo", "Logo TrayHawk"),
    SetTrayUsage => ("Week in %", "Týždeň v %"),
    SetUsageAccount => ("Number shows", "Číslo ukazuje"),
    SetUsageHighest => ("Highest week", "Najvyšší týždeň"),
    SetDetail => ("Week details", "Podrobnosti týždňa"),
    SetDetailCompact => ("Compact", "Stručne"),
    SetDetailFull => ("Full", "Podrobne"),
    ApiBilling => ("API billing", "platí sa z kreditu"),
    ApiEquivalent => ("API-equivalent: {} this month", "ekvivalent API: {} tento mesiac"),
    BudgetPerMonth => ("budget {} USD per month", "rozpočet {} USD na mesiac"),
    NoBudget => ("no budget", "bez rozpočtu"),
    MonthOfBudget => ("of {} USD this month", "tento mesiac z {} USD"),
    ThisMonth => ("this month", "tento mesiac"),
    Usd => ("{} USD", "{} USD"),
    Tokens => ("{} tokens", "{} tok"),
    TokensDetail => (
        "in {} · out {} · cache write {} · cache read {}",
        "vstup {} · výstup {} · zápis cache {} · čítanie cache {}"
    ),
    NoPrice => ("no price: {}", "bez ceny: {}"),
    CostsCounting => ("counting…", "počítam…"),
}

/// Replaces the `{}` marks of a text one by one with the arguments (no `format!` with a runtime string).
/// Surplus marks stay empty, surplus arguments are dropped.
pub fn tf(lang: Lang, key: Key, args: &[&str]) -> String {
    let text = t(lang, key);
    let mut out = String::with_capacity(text.len() + 16);
    let mut it = args.iter();
    let mut rest = text;
    while let Some(i) = rest.find("{}") {
        out.push_str(&rest[..i]);
        out.push_str(it.next().copied().unwrap_or(""));
        rest = &rest[i + 2..];
    }
    out.push_str(rest);
    out
}

/// Text of a key in the current language.
pub fn tr(key: Key) -> &'static str {
    t(lang(), key)
}

/// Text with arguments in the current language.
pub fn trf(key: Key, args: &[&str]) -> String {
    tf(lang(), key, args)
}

/// Whether a session title starts with the "continued" label in any language (titles are kept as they were made).
pub fn is_continued_title(title: &str) -> bool {
    title.starts_with(t(Lang::En, Key::Continued)) || title.starts_with(t(Lang::Sk, Key::Continued))
}

/// Whether the title is the "no prompt" placeholder in any language.
pub fn is_no_prompt_title(title: &str) -> bool {
    title == t(Lang::En, Key::TitleNoPrompt) || title == t(Lang::Sk, Key::TitleNoPrompt)
}

// --- Numbers ---

/// Number with the language's decimal mark: English a point, Slovak a comma.
pub fn decimal(lang: Lang, x: f64, places: usize) -> String {
    let s = format!("{x:.places$}");
    match lang {
        Lang::En => s,
        Lang::Sk => s.replace('.', ","),
    }
}

/// Percentage with one decimal: English "41.2%", Slovak "41,2 %".
pub fn percent(lang: Lang, x: f64) -> String {
    match lang {
        Lang::En => format!("{}%", decimal(lang, x, 1)),
        Lang::Sk => format!("{} %", decimal(lang, x, 1)),
    }
}

/// Amount in USD: whole numbers without decimals ("190"), otherwise two decimals ("12.50", Slovak "12,50").
pub fn amount(lang: Lang, usd: f64) -> String {
    if usd.fract() == 0.0 && usd.abs() < 1e12 {
        format!("{}", usd as i64)
    } else {
        decimal(lang, usd, 2)
    }
}

/// Number of agents: English "1 agent" and "{n} agents"; Slovak "1 agent", "2 až 4 agenti", "5 a viac agentov".
pub fn agent_count(lang: Lang, n: usize) -> String {
    let (key, text) = match (lang, n) {
        (_, 1) => (Key::Agent1, "1".to_string()),
        (Lang::En, _) => (Key::AgentsMany, n.to_string()),
        (Lang::Sk, 2..=4) => (Key::AgentsFew, n.to_string()),
        (Lang::Sk, _) => (Key::AgentsMany, n.to_string()),
    };
    tf(lang, key, &[&text])
}

// --- Days and times ---

const WEEKDAYS_EN: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
const WEEKDAYS_SK: [&str; 7] = ["ne", "po", "ut", "st", "št", "pi", "so"];
const MONTHS_EN: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

/// Short day of the week, 0 = Sunday.
pub fn weekday_short(lang: Lang, weekday: u16) -> &'static str {
    let i = (weekday % 7) as usize;
    match lang {
        Lang::En => WEEKDAYS_EN[i],
        Lang::Sk => WEEKDAYS_SK[i],
    }
}

/// Weekday, date and time, one form in the whole window: English "Fri 5 Dec 19:24", Slovak "pi 5. 12. 19:24".
pub fn day_and_time(lang: Lang, c: LocalTime) -> String {
    let wd = weekday_short(lang, c.weekday);
    match lang {
        Lang::En => format!("{wd} {} {} {}:{:02}", c.day, MONTHS_EN[(c.month.clamp(1, 12) - 1) as usize], c.h, c.m),
        Lang::Sk => format!("{wd} {}. {}. {}:{:02}", c.day, c.month, c.h, c.m),
    }
}

/// Session start: the time only for today, "yesterday <time>" for yesterday, otherwise weekday, date and time.
pub fn when(lang: Lang, c: LocalTime, today: LocalTime, yesterday: LocalTime) -> String {
    let hm = format!("{}:{:02}", c.h, c.m);
    if (c.year, c.month, c.day) == (today.year, today.month, today.day) {
        hm
    } else if (c.year, c.month, c.day) == (yesterday.year, yesterday.month, yesterday.day) {
        tf(lang, Key::Yesterday, &[&hm])
    } else {
        day_and_time(lang, c)
    }
}

/// Reset of a limit window: the time only for today, otherwise weekday, date and time, English "Thu 10 Dec 12:00",
/// Slovak "št 10. 12. 12:00".
pub fn reset_when(lang: Lang, c: LocalTime, today: LocalTime) -> String {
    if (c.year, c.month, c.day) == (today.year, today.month, today.day) {
        return format!("{}:{:02}", c.h, c.m);
    }
    day_and_time(lang, c)
}

/// Length of time: "< 1 min", "12 min", "1 h 05 min", "2 d 3 h".
pub fn duration(lang: Lang, s: i64) -> String {
    let min = s.max(0) / 60;
    if min < 1 {
        t(lang, Key::DurLessMin).to_string()
    } else if min < 60 {
        tf(lang, Key::DurMin, &[&min.to_string()])
    } else if min < 24 * 60 {
        tf(lang, Key::DurHourMin, &[&(min / 60).to_string(), &format!("{:02}", min % 60)])
    } else {
        tf(lang, Key::DurDayHour, &[&(min / 1440).to_string(), &((min % 1440) / 60).to_string()])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limits_doc_quotes_the_real_text() {
        // docs/limits.md quotes what the window shows when limits are off; the two must not drift apart
        let doc = include_str!("../docs/limits.md");
        assert!(doc.contains(t(Lang::En, Key::LimitsOff)), "docs/limits.md does not quote Key::LimitsOff");
    }

    #[test]
    fn header_words() {
        let sk = |k: Key| t(Lang::Sk, k);
        assert_eq!((sk(Key::LimitWeek), sk(Key::LimitFiveHours), sk(Key::LimitResets), sk(Key::LimitAfterReset)), ("týždeň", "5 h", "reset {}", "po resete"));
        assert_eq!((sk(Key::LimitMeasured), sk(Key::LimitMeasuredNow)), ("meranie pred {}", "meranie práve teraz"));
        assert_eq!((sk(Key::MonthOfBudget), sk(Key::ThisMonth), sk(Key::ApiBilling)), ("tento mesiac z {} USD", "tento mesiac", "platí sa z kreditu"));
        assert_eq!(tf(Lang::Sk, Key::MonthOfBudget, &["190"]), "tento mesiac z 190 USD");
        assert_eq!(tf(Lang::En, Key::MonthOfBudget, &["190"]), "of 190 USD this month");
        assert_eq!(tf(Lang::En, Key::LimitMeasured, &["13 min"]), "measured 13 min ago");
        assert_eq!(tf(Lang::Sk, Key::LimitMeasured, &["13 min"]), "meranie pred 13 min");
        assert_eq!((percent(Lang::Sk, 84.8), percent(Lang::En, 84.8)), ("84,8 %".to_string(), "84.8%".to_string()));
        assert_eq!(sk(Key::SettingsTip), "Nastavenia (Ctrl+,)");
    }

    fn count_marks(s: &str) -> usize {
        s.matches("{}").count()
    }

    #[test]
    fn every_key_has_both_languages() {
        assert!(!ALL_KEYS.is_empty());
        for &k in ALL_KEYS {
            let (en, sk) = (t(Lang::En, k), t(Lang::Sk, k));
            assert!(!en.trim().is_empty(), "{} has no English text", key_name(k));
            assert!(!sk.trim().is_empty(), "{} has no Slovak text", key_name(k));
            assert_eq!(count_marks(en), count_marks(sk), "{}: different number of {{}} in en and sk", key_name(k));
        }
    }

    #[test]
    fn keys_are_unique_and_counted() {
        // every variant appears once, in the order of the table
        let mut seen = std::collections::HashSet::new();
        for &k in ALL_KEYS {
            assert!(seen.insert(key_name(k)), "{} twice", key_name(k));
        }
        assert_eq!(seen.len(), ALL_KEYS.len());
        assert_eq!(ALL_KEYS[0], Key::StepPrompt);
        assert_eq!(*ALL_KEYS.last().unwrap(), Key::CostsCounting);
    }

    #[test]
    fn english_has_no_diacritics_and_no_dashes() {
        for &k in ALL_KEYS {
            for c in t(Lang::En, k).chars() {
                assert!(!"áäčďéěíĺľňóôŕřšťúůýžÁÄČĎÉĚÍĹĽŇÓÔŔŘŠŤÚŮÝŽ".contains(c), "{}: {c} in English", key_name(k));
            }
            for l in [Lang::En, Lang::Sk] {
                assert!(!t(l, k).contains(['\u{2013}', '\u{2014}']), "{}: a dash", key_name(k));
            }
        }
    }

    #[test]
    fn windows_language_ids() {
        assert_eq!(lang_from_langid(0x041B), Lang::Sk);
        assert_eq!(lang_from_langid(0x0409), Lang::En);
        assert_eq!(lang_from_langid(0x0405), Lang::En, "Czech is English here");
        assert_eq!(lang_from_langid(0x0407), Lang::En);
        let _ = system_lang();
    }

    #[test]
    fn language_setting_resolves() {
        assert_eq!(resolve(LangSetting::En), Lang::En);
        assert_eq!(resolve(LangSetting::Sk), Lang::Sk);
    }

    #[test]
    fn replacement_marks() {
        assert_eq!(tf(Lang::En, Key::BalloonFinished, &["A", "t", "5 min"]), "A finished: t (5 min)");
        assert_eq!(tf(Lang::En, Key::BalloonWaitingApproval, &["work", "Fix"]), "work: Fix is waiting for approval");
        assert_eq!(tf(Lang::Sk, Key::BalloonWaitingReply, &["work", "Fix"]), "work: Fix čaká na odpoveď");
        assert_eq!(tf(Lang::Sk, Key::TipWaiting, &["2"]), "TrayHawk: 2 čaká");
        assert_eq!(tf(Lang::Sk, Key::BalloonStarted, &["A", "t"]), "A začal: t");
        assert_eq!(tf(Lang::En, Key::StepReads, &[]), "Reads: ");
        assert_eq!(tf(Lang::En, Key::StepStartsWorkflow, &["x"]), "Starts workflow");
    }

    #[test]
    fn counts_and_numbers() {
        assert_eq!(agent_count(Lang::Sk, 1), "1 agent");
        assert_eq!(agent_count(Lang::Sk, 2), "2 agenti");
        assert_eq!(agent_count(Lang::Sk, 4), "4 agenti");
        assert_eq!(agent_count(Lang::Sk, 5), "5 agentov");
        assert_eq!(agent_count(Lang::En, 1), "1 agent");
        assert_eq!(agent_count(Lang::En, 2), "2 agents");
        assert_eq!(decimal(Lang::Sk, 111.666, 2), "111,67");
        assert_eq!(decimal(Lang::En, 111.666, 2), "111.67");
        assert_eq!(percent(Lang::En, 41.2), "41.2%");
        assert_eq!(percent(Lang::Sk, 41.2), "41,2 %");
        assert_eq!(amount(Lang::En, 190.0), "190");
        assert_eq!(amount(Lang::Sk, 12.5), "12,50");
        assert_eq!(amount(Lang::En, 12.5), "12.50");
    }

    fn at(weekday: u16, month: u16, day: u16, h: u16, m: u16) -> LocalTime {
        LocalTime { year: 2026, month, day, weekday, h, m, s: 0 }
    }

    #[test]
    fn day_and_time_one_english_format() {
        // "last seen" and a reset read the same way in English: "Sat 5 Dec 17:57"
        let c = at(6, 12, 5, 17, 57);
        assert_eq!(day_and_time(Lang::En, c), "Sat 5 Dec 17:57");
        assert_eq!(reset_when(Lang::En, c, at(1, 12, 1, 9, 0)), "Sat 5 Dec 17:57");
        assert_eq!(day_and_time(Lang::Sk, c), "so 5. 12. 17:57");
        assert_eq!(reset_when(Lang::Sk, at(4, 12, 10, 12, 0), at(1, 12, 7, 9, 0)), "št 10. 12. 12:00");
    }

    #[test]
    fn days_and_durations() {
        let c = at(5, 12, 5, 19, 24);
        assert_eq!(day_and_time(Lang::En, c), "Fri 5 Dec 19:24");
        assert_eq!(day_and_time(Lang::Sk, c), "pi 5. 12. 19:24");
        let (today, yesterday) = (at(1, 12, 8, 10, 0), at(0, 12, 7, 10, 0));
        assert_eq!(when(Lang::En, at(1, 12, 8, 9, 5), today, yesterday), "9:05");
        assert_eq!(when(Lang::En, at(0, 12, 7, 21, 0), today, yesterday), "yesterday 21:00");
        assert_eq!(when(Lang::Sk, at(0, 12, 7, 21, 0), today, yesterday), "včera 21:00");
        assert_eq!(when(Lang::Sk, c, today, yesterday), "pi 5. 12. 19:24");
        assert_eq!(weekday_short(Lang::En, 0), "Sun");
        assert_eq!(weekday_short(Lang::Sk, 4), "št");
        for l in [Lang::En, Lang::Sk] {
            assert_eq!(duration(l, 30), "< 1 min");
            assert_eq!(duration(l, 65 * 60), "1 h 05 min");
            assert_eq!(duration(l, 12 * 60), "12 min");
            assert_eq!(duration(l, 51 * 3600 + 120), "2 d 3 h");
        }
    }

    #[test]
    fn slovak_texts_of_other_modules() {
        use crate::costs::{tokens_detail_in, Summary, Usage};
        use crate::data::describe_tool_in;
        let input = crate::json::parse(r#"{"pattern":"pub fn","command":"cargo test"}"#).unwrap();
        assert_eq!(describe_tool_in(Lang::Sk, "Grep", &input).1, "Hľadá v súboroch: pub fn");
        assert_eq!(describe_tool_in(Lang::Sk, "Bash", &input).1, "Príkaz: cargo test");
        assert_eq!(describe_tool_in(Lang::Sk, "Nothing", &input).1, "Nástroj Nothing");
        let s = Summary {
            usage: Usage { input: 12_000, output: 3_400, cache_write_5m: 200_000, cache_write_1h: 10_000, cache_read: 1_100_000 },
            usd: 3.45,
            requests: 3,
            unpriced: vec![],
        };
        assert_eq!(tokens_detail_in(Lang::Sk, &s), "vstup 12,0k · výstup 3,4k · zápis cache 210k · čítanie cache 1,1M · 3,45 USD");
        assert_eq!(agent_count(Lang::Sk, 3), "3 agenti");
        assert_eq!(agent_count(Lang::Sk, 5), "5 agentov");
    }

    #[test]
    fn title_placeholders_are_recognised_in_any_language() {
        assert!(is_no_prompt_title("(no prompt)") && is_no_prompt_title("(bez zadania)"));
        assert!(!is_no_prompt_title("something"));
        assert!(is_continued_title("Continued: x") && is_continued_title("Pokračovanie: x"));
    }

    #[test]
    fn global_language_round_trip() {
        // the global is shared by all tests: only set what it already is
        let now = lang();
        set_lang(now);
        assert_eq!(lang(), now);
    }
}
