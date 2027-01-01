//! The command line: what commands exist, parsing their arguments, and help.

use std::ffi::OsString;

use crate::error::{Error, Result};
use crate::provider::{Provider, Registry};
use crate::ui::{banner, ink};
use crate::util::distance;

pub struct Arg {
    pub name: &'static str,
    pub required: bool,
    pub help: &'static str,
}

pub struct Opt {
    pub short: Option<char>,
    pub long: &'static str,
    /// The value's name, for options that take one.
    pub value: Option<&'static str>,
    pub help: &'static str,
}

pub struct Spec {
    /// `switch`, or `keeper start` for a subcommand.
    pub name: &'static str,
    pub alias: Option<&'static str>,
    pub about: &'static str,
    pub args: &'static [Arg],
    pub opts: &'static [Opt],
    /// Everything after the arguments belongs to the CLI being run.
    pub passthrough: bool,
}

const fn arg(name: &'static str, help: &'static str) -> Arg {
    Arg { name, required: false, help }
}

const fn needed(name: &'static str, help: &'static str) -> Arg {
    Arg { name, required: true, help }
}

const fn flag(short: Option<char>, long: &'static str, help: &'static str) -> Opt {
    Opt { short, long, value: None, help }
}

const fn valued(short: Option<char>, long: &'static str, value: &'static str, help: &'static str) -> Opt {
    Opt { short, long, value: Some(value), help }
}

const fn spec(
    name: &'static str,
    alias: Option<&'static str>,
    about: &'static str,
    args: &'static [Arg],
    opts: &'static [Opt],
) -> Spec {
    Spec { name, alias, about, args, opts, passthrough: false }
}

const PROVIDER: &str = "claude, codex or a declared one (see: tg providers)";
const ONE_PROVIDER: &str = "only this provider";
const JSON: Opt = flag(None, "json", "output machine-readable JSON");
const AUTH_NAME: Arg = arg("name", "profile to create, or an existing one to re-authenticate");
const AUTH_HOME: Opt = flag(None, "home", "create the profile in its own account home (see: tg home)");
const INTERVAL: Opt = valued(None, "interval", "duration", "how often to check: 30s, 5m, 1h (default: 5m)");

pub static COMMANDS: &[Spec] = &[
    spec(
        "auth",
        Some("login"),
        "Log in to a provider and save the session as a profile",
        &[arg("provider", PROVIDER), AUTH_NAME],
        &[AUTH_HOME],
    ),
    spec(
        "switch",
        Some("use"),
        "Switch the active account for a provider",
        &[arg("provider", PROVIDER), arg("name", "account name (or its email) to switch to")],
        &[],
    ),
    spec(
        "add",
        None,
        "Save the current live session as a named account",
        &[arg("provider", PROVIDER), arg("name", "account name (default: the account's email)")],
        &[
            valued(Some('l'), "label", "label", "human-friendly label (e.g. email)"),
            flag(Some('f'), "force", "overwrite an existing account without confirming"),
        ],
    ),
    spec("list", Some("ls"), "List saved accounts", &[arg("provider", ONE_PROVIDER)], &[JSON]),
    spec(
        "current",
        Some("status"),
        "Show the live account for each provider (then open the hub on a terminal)",
        &[arg("provider", ONE_PROVIDER)],
        &[JSON],
    ),
    spec(
        "sync",
        None,
        "Capture token refreshes / re-auths from live sessions and homes into the vault",
        &[arg("provider", ONE_PROVIDER)],
        &[],
    ),
    spec(
        "rename",
        Some("mv"),
        "Rename a saved account",
        &[arg("provider", PROVIDER), arg("old", "current account name"), arg("new", "new account name")],
        &[],
    ),
    spec(
        "remove",
        Some("rm"),
        "Forget a saved account (does not log you out)",
        &[arg("provider", PROVIDER), arg("name", "account name to remove")],
        &[flag(Some('y'), "yes", "skip the confirmation prompt")],
    ),
    spec(
        "export",
        None,
        "Export saved accounts as JSON (contains credentials)",
        &[arg("provider", ONE_PROVIDER)],
        &[valued(Some('o'), "out", "file", "write to a file instead of stdout")],
    ),
    spec(
        "import",
        None,
        "Import saved accounts from a JSON export",
        &[needed("file", "path to an exported JSON file")],
        &[flag(None, "overwrite", "replace accounts that already exist")],
    ),
    spec(
        "home",
        None,
        "Give a profile its own config dir, so its CLI keeps the only copy of the login",
        &[arg("provider", PROVIDER), arg("name", "profile to move into (or out of) its own home")],
        &[
            flag(None, "login", "create a new profile by logging in inside a fresh home"),
            flag(None, "leave", "move the profile back to the vault (switchable again)"),
        ],
    ),
    Spec {
        name: "run",
        alias: None,
        about: "Run a provider's CLI as a profile in its own home (tg run claude work --resume)",
        args: &[needed("provider", PROVIDER), needed("name", "profile with a home")],
        opts: &[],
        passthrough: true,
    },
    spec(
        "env",
        None,
        "Print shell lines that point this shell at a profile's home: eval \"$(tg env claude work)\"",
        &[needed("provider", PROVIDER), needed("name", "profile with a home")],
        &[valued(None, "shell", "shell", "posix, fish or powershell (default: detected)")],
    ),
    spec("keeper", None, "Background watcher that captures token rotations and warns before logins end", &[], &[]),
    spec("keeper start", None, "Start the keeper in the background", &[], &[INTERVAL]),
    spec("keeper stop", None, "Stop the background watcher", &[], &[]),
    spec("keeper status", None, "Show whether it runs, its last check and any login warnings", &[], &[JSON]),
    spec(
        "keeper run",
        None,
        "Run the watcher in the foreground (what `start` launches)",
        &[],
        &[
            INTERVAL,
            flag(None, "once", "check once and exit"),
            flag(None, "no-notify", "don't show desktop notifications"),
        ],
    ),
    spec("providers", None, "List providers, including your own declared in ~/.toguru/providers", &[], &[JSON]),
    spec(
        "providers init",
        None,
        "Write a starter definition for a new provider",
        &[needed("id", "lowercase id, e.g. gemini")],
        &[],
    ),
    spec(
        "update",
        None,
        "Update toguru to the latest published version",
        &[],
        &[
            flag(None, "check", "only check whether a newer version exists"),
            valued(None, "pm", "manager", "force the package manager: npm, bun, pnpm or yarn"),
        ],
    ),
];

/// `tg <provider> auth [name]`; the provider is filled in when run.
static PROVIDER_AUTH: Spec =
    spec("auth", Some("login"), "Log in and save the session as a profile", &[AUTH_NAME], &[AUTH_HOME]);

/// A command line, understood.
pub struct Invocation<'r> {
    pub spec: &'static Spec,
    /// Set for `tg <provider> auth`.
    pub provider: Option<&'r Provider>,
    args: Vec<String>,
    opts: Vec<(&'static str, String)>,
    /// What `tg run` hands on.
    pub rest: Vec<OsString>,
}

impl Invocation<'_> {
    pub fn arg(&self, index: usize) -> Option<&str> {
        self.args.get(index).map(String::as_str)
    }

    pub fn has(&self, option: &str) -> bool {
        self.value(option).is_some()
    }

    pub fn value(&self, option: &str) -> Option<&str> {
        self.opts.iter().rev().find(|(name, _)| *name == option).map(|(_, value)| value.as_str())
    }
}

pub enum Parsed<'r> {
    Run(Invocation<'r>),
    /// Text to print, and whether asking for it was the point (or a mistake).
    Help(String, bool),
}

fn usage(message: String) -> Error {
    Error::hint(message, "add --help for usage")
}

fn children(name: &str) -> impl Iterator<Item = &'static Spec> {
    COMMANDS.iter().filter(move |spec| spec.name.split_once(' ').is_some_and(|(parent, _)| parent == name))
}

fn top_level() -> impl Iterator<Item = &'static Spec> {
    COMMANDS.iter().filter(|spec| !spec.name.contains(' '))
}

pub fn parse(registry: &Registry, words: Vec<OsString>) -> Result<Parsed<'_>> {
    let mut words = words.into_iter().peekable();
    let mut first = words.next().unwrap_or_default().to_string_lossy().into_owned();
    let mut wants_help = false;
    if first == "help" {
        wants_help = true;
        first = words.next().map_or_else(|| "--help".into(), |word| word.to_string_lossy().into_owned());
    }
    match first.as_str() {
        "-h" | "--help" => return Ok(Parsed::Help(overview(registry), true)),
        "-v" | "--version" => return Ok(Parsed::Help(env!("CARGO_PKG_VERSION").into(), true)),
        _ if first.starts_with('-') => return Err(usage(format!("Unknown option '{first}'."))),
        _ => {}
    }

    let (spec, provider) = if let Some(spec) = top_level().find(|spec| spec.name == first || spec.alias == Some(&first))
    {
        let sub = words.peek().and_then(|word| word.to_str()).and_then(|word| {
            children(spec.name).find(|child| child.name.split_once(' ').is_some_and(|(_, name)| name == word))
        });
        if sub.is_some() {
            words.next();
        }
        (sub.unwrap_or(spec), None)
    } else if let Some(provider) = registry.find(&first) {
        match words.next().map(|word| word.to_string_lossy().into_owned()).as_deref() {
            Some("auth" | "login") => (&PROVIDER_AUTH, Some(provider)),
            None => return Ok(Parsed::Help(provider_help(provider), wants_help)),
            Some("-h" | "--help") => return Ok(Parsed::Help(provider_help(provider), true)),
            Some(other) => {
                return Err(Error::hint(
                    format!("Unknown command '{} {other}'.", provider.id),
                    format!("Did you mean: tg switch {0} {other}   or: tg {0} auth {other}", provider.id),
                ));
            }
        }
    } else {
        return Err(unknown_command(registry, &first));
    };
    if wants_help {
        return Ok(Parsed::Help(command_help(spec, provider), true));
    }
    parse_arguments(spec, provider, words)
}

fn parse_arguments<'r>(
    spec: &'static Spec,
    provider: Option<&'r Provider>,
    mut words: impl Iterator<Item = OsString>,
) -> Result<Parsed<'r>> {
    let mut parsed = Invocation { spec, provider, args: Vec::new(), opts: Vec::new(), rest: Vec::new() };
    let mut only_args = false;
    while let Some(raw) = words.next() {
        let word = raw.to_string_lossy().into_owned();
        if !only_args && word == "--" {
            only_args = true;
        } else if !only_args && word.len() > 1 && word.starts_with('-') {
            if word == "-h" || word == "--help" {
                return Ok(Parsed::Help(command_help(spec, provider), true));
            }
            let (option, inline) = find_option(spec, &word)?;
            let value = match (option.value, inline) {
                (None, None) => String::new(),
                (None, Some(_)) => return Err(usage(format!("--{} doesn't take a value.", option.long))),
                (Some(_), Some(value)) => value,
                (Some(name), None) => match words.next() {
                    Some(value) => value.to_string_lossy().into_owned(),
                    None => return Err(usage(format!("--{} needs a <{name}>.", option.long))),
                },
            };
            parsed.opts.push((option.long, value));
        } else {
            parsed.args.push(word);
            if spec.passthrough && parsed.args.len() == spec.args.len() {
                // `tg run claude work -- --resume`: the first `--` is ours.
                parsed.rest = words.by_ref().collect();
                if parsed.rest.first().is_some_and(|word| word == "--") {
                    parsed.rest.remove(0);
                }
            }
        }
    }
    if parsed.args.is_empty() && children(spec.name).next().is_some() && spec.opts.is_empty() {
        return Ok(Parsed::Help(command_help(spec, provider), false));
    }
    if let Some(missing) = spec.args.iter().skip(parsed.args.len()).find(|arg| arg.required) {
        return Err(usage(format!("Missing <{}> for 'tg {}'.", missing.name, spec.name)));
    }
    if let Some(extra) = parsed.args.get(spec.args.len()) {
        return Err(usage(format!("Unexpected '{extra}' after 'tg {}'.", spec.name)));
    }
    Ok(Parsed::Run(parsed))
}

/// The option a word names, and the value attached to it (`--out=x`, `-ox`).
fn find_option(spec: &'static Spec, word: &str) -> Result<(&'static Opt, Option<String>)> {
    let found = if let Some(long) = word.strip_prefix("--") {
        let (name, value) = long.split_once('=').map_or((long, None), |(name, value)| (name, Some(value.to_owned())));
        spec.opts.iter().find(|option| option.long == name).map(|option| (option, value))
    } else {
        let mut letters = word[1..].chars();
        let short = letters.next();
        let value = Some(letters.as_str().to_owned()).filter(|value| !value.is_empty());
        spec.opts.iter().find(|option| option.short == short).map(|option| (option, value))
    };
    found.ok_or_else(|| usage(format!("Unknown option '{word}' for 'tg {}'.", spec.name)))
}

fn unknown_command(registry: &Registry, word: &str) -> Error {
    let names = top_level().flat_map(|spec| [Some(spec.name), spec.alias]).flatten();
    let names = names.chain(registry.providers.iter().flat_map(Provider::names));
    let closest = names.map(|name| (distance(word, name), name)).min();
    match closest {
        Some((edits, name)) if edits <= 2 && edits < word.chars().count() => {
            Error::hint(format!("Unknown command '{word}'."), format!("Did you mean: tg {name}"))
        }
        _ => usage(format!("Unknown command '{word}'.")),
    }
}

/* --- help --- */

fn title(text: &str) -> String {
    ink::bold(&ink::pink(text))
}

/// Two aligned columns. `paint` colours the first, after it's measured.
fn table(rows: &[(String, String)], paint: fn(&str) -> String) -> String {
    let width = rows.iter().map(|(left, _)| left.chars().count()).max().unwrap_or(0);
    rows.iter()
        .map(|(left, right)| {
            let pad = " ".repeat(width - left.chars().count());
            format!("  {}{pad}  {right}\n", paint(left))
        })
        .collect()
}

fn signature(spec: &Spec) -> String {
    let mut text = spec.name.to_owned();
    if let Some(alias) = spec.alias {
        text += &format!("|{alias}");
    }
    for arg in spec.args {
        text += &if arg.required { format!(" <{}>", arg.name) } else { format!(" [{}]", arg.name) };
    }
    if spec.passthrough {
        text += " [args…]";
    }
    text
}

fn overview(registry: &Registry) -> String {
    let mut commands: Vec<_> = top_level().map(|spec| (signature(spec), spec.about.to_owned())).collect();
    for provider in &registry.providers {
        commands.push((format!("{} auth [name]", provider.id), format!("Log in to {}", provider.name)));
    }
    let options = [
        ("-v, --version".to_owned(), "print the version number".to_owned()),
        ("-h, --help".to_owned(), "show help, also for a command: tg switch --help".to_owned()),
    ];
    format!(
        "{}\n\n{} tg [command]\n\n{}\n\n{}\n{}\n{}\n{}",
        banner(),
        title("Usage:"),
        ink::muted("Just run tg to pick an account from a menu."),
        title("Commands:"),
        table(&commands, ink::rose),
        title("Options:"),
        table(&options, ink::blue).trim_end(),
    )
}

fn provider_help(provider: &Provider) -> String {
    format!(
        "{} tg {} auth [name]\n\n{}",
        title("Usage:"),
        provider.names().collect::<Vec<_>>().join("|"),
        format_args!("Log in to {} and save the session as a profile.", provider.name),
    )
}

fn command_help(spec: &'static Spec, provider: Option<&Provider>) -> String {
    let group = provider.map(|provider| format!("{} ", provider.id)).unwrap_or_default();
    let mut text = format!("{} tg {group}{}\n\n{}\n", title("Usage:"), signature(spec), spec.about);
    let subs: Vec<_> = children(spec.name).map(|sub| (signature(sub), sub.about.to_owned())).collect();
    if !subs.is_empty() {
        text += &format!("\n{}\n{}", title("Commands:"), table(&subs, ink::rose));
    }
    let args: Vec<_> = spec.args.iter().map(|arg| (arg.name.to_owned(), arg.help.to_owned())).collect();
    if !args.is_empty() {
        text += &format!("\n{}\n{}", title("Arguments:"), table(&args, ink::lavender));
    }
    let mut options: Vec<_> = spec
        .opts
        .iter()
        .map(|option| {
            let short = option.short.map(|c| format!("-{c}, ")).unwrap_or_default();
            let value = option.value.map(|name| format!(" <{name}>")).unwrap_or_default();
            (format!("{short}--{}{value}", option.long), option.help.to_owned())
        })
        .collect();
    options.push(("-h, --help".into(), "show this help".into()));
    text += &format!("\n{}\n{}", title("Options:"), table(&options, ink::blue));
    text.trim_end().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::sandbox;

    fn with<T>(line: &str, check: impl FnOnce(Result<Parsed>) -> T) -> T {
        let _home = sandbox();
        let registry = Registry::load();
        check(parse(&registry, line.split_whitespace().map(OsString::from).collect()))
    }

    fn run<T>(line: &str, check: impl FnOnce(&Invocation) -> T) -> T {
        with(line, |parsed| match parsed.unwrap() {
            Parsed::Run(invocation) => check(&invocation),
            Parsed::Help(text, _) => panic!("{line}: got help: {text}"),
        })
    }

    #[test]
    fn options_go_anywhere_and_take_values_every_usual_way() {
        for line in ["export codex -o x", "export -ox codex", "export --out=x codex", "export --out x codex"] {
            run(line, |call| assert_eq!((call.arg(0), call.value("out")), (Some("codex"), Some("x")), "{line}"));
        }
        run("rm codex -- -odd", |call| assert_eq!(call.arg(1), Some("-odd")));
    }

    #[test]
    fn run_hands_everything_after_the_name_on() {
        let rest = |line| run(line, |call| call.rest.clone());
        assert_eq!(rest("run claude work --resume -h"), ["--resume", "-h"]);
        assert_eq!(rest("run claude work -- --resume"), ["--resume"]);
        assert_eq!(rest("run claude work -- -- x"), ["--", "x"]);
        assert!(rest("run claude work").is_empty());
    }

    #[test]
    fn aliases_subcommands_and_providers() {
        run("use GPT a", |call| assert_eq!(call.spec.name, "switch"));
        run("keeper start --interval 30s", |call| assert_eq!(call.spec.name, "keeper start"));
        run("anthropic login work", |call| {
            assert_eq!((call.provider.unwrap().id.as_str(), call.arg(0)), ("claude", Some("work")));
        });
    }

    #[test]
    fn mistakes_are_errors() {
        for line in
            ["lst", "list a b", "list --nope", "run claude", "export -o", "list --json=1", "--nope", "claude work"]
        {
            with(line, |parsed| assert!(parsed.is_err(), "{line}"));
        }
        with("lst", |parsed| match parsed.err() {
            Some(Error::User { hint: Some(hint), .. }) => assert!(hint.ends_with("tg list"), "{hint}"),
            _ => panic!("expected a hint"),
        });
        for line in ["keeper", "claude"] {
            with(line, |parsed| assert!(matches!(parsed, Ok(Parsed::Help(_, false))), "{line}"));
        }
    }

    #[test]
    fn every_command_has_help() {
        for spec in COMMANDS {
            with(&format!("{} --help", spec.name), |parsed| assert!(matches!(parsed, Ok(Parsed::Help(_, true)))));
        }
    }
}
