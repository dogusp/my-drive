//! Logging for my-drive's programs (the daemon, the window and the command-line tool): where
//! logs go, how much of them, and how each line is written.
//!
//! [`init`] logs to standard error. The user picks what to log with [`ENV_VAR`]; whatever is
//! picked, crates that are not ours log events at `info` at most and spans at `warn` at most
//! (ARCHITECTURE §12), so zbus message bodies and HTTP headers never reach the logs and a
//! library's routine spans do not decorate every line.
//!
//! Each event is exactly one line of at most [`LINE_CAP`] bytes; each value shows at most its
//! first [`VALUE_CAP`] bytes of original text, longer ones cut and marked
//! `…[truncated N bytes]`: inside the field's quotes (`name="text…[truncated N bytes]"`), or
//! after a space when it is the message (`text …[truncated N bytes]`), which has no quotes to
//! hold the marker apart from its last word. A line cut at its cap is marked the same way inside
//! the value it was cut in, and after a space anywhere else (in the message, or between fields,
//! keeping only whole ones), so it never ends with a name and no value. The line is `[time or <priority>] LEVEL [span{fields}: ]target:
//! message name="value" …`: the message comes first, unquoted, and every field after it is
//! quoted, numbers too. In everything a line holds (the message, `%` and `?` fields, errors,
//! spans, targets) backslashes and double quotes are escaped, and so is every control
//! character, the line and paragraph separators, every character that does not show
//! (`General_Category=Cf` and `Default_Ignorable_Code_Point`) and every enclosing mark (`Me`),
//! from the Unicode Character Database. A combining mark (`Mn`, `Mc`) shows only on a character
//! of its own text, at most three in a row; one that would attach to the line's own quotes, `=`
//! or separators or to an escape, or would stack higher, is escaped. So text from outside
//! cannot start a line, pass for a field, rewrite the terminal, or reorder, hide or draw over
//! what the journal viewer shows (ARCHITECTURE §10). `%` and `?` differ in
//! what they show (`Display` or `Debug`), not in how safely.
//!
//! **The rule for callers:** text from outside (file names, server messages, errors, anything a
//! user or a server chose) goes into fields, never into the format string:
//! `warn!(file = %name, error = %chain(&problem), "cannot read the file")`, not
//! `warn!("cannot read {name}: {problem}")`. Escaping keeps either form from forging anything,
//! but only fields keep the message a fixed, searchable sentence and mark which part came from
//! outside.
//!
//! When standard error is the journal, each line starts with its syslog priority (`<3>` error,
//! `<4>` warning, `<6>` info, `<7>` debug and trace), which journald reads as the entry's
//! priority, and has no timestamp, which journald keeps itself.

mod format;
mod unicode_tables;

use std::{error::Error as StdError, io};

use tracing::{Level, Metadata, level_filters::LevelFilter};
use tracing_subscriber::{
    EnvFilter, Layer, Registry,
    filter::{FilterExt, FilterFn, Targets, filter_fn},
    fmt::MakeWriter,
    layer::SubscriberExt,
    util::{SubscriberInitExt, TryInitError},
};

pub use format::{LINE_CAP, VALUE_CAP, escape, must_escape};

/// The environment variable that says what to log: a level (`off`, `error`, `warn`, `info`,
/// `debug`, `trace`) or `tracing` directives such as `info,my_drived=debug`. Directives without
/// a bare level silence every target they do not name.
pub const ENV_VAR: &str = "MY_DRIVE_LOG";

/// What is logged when [`ENV_VAR`] is unset or invalid.
pub const DEFAULT_DIRECTIVES: &str = "info";

/// The prefix of the log target of every crate of this project (`my_drived`, `my_drive_ipc`,
/// `my_drive_log`…). Targets are module paths, and matched by prefix.
const OUR_TARGETS: &str = "my_drive";

/// The most verbose level crates that are not ours may log events at.
const THIRD_PARTY_CAP: LevelFilter = LevelFilter::INFO;

/// The most verbose level spans of crates that are not ours are shown at: their routine spans
/// (zbus's `dispatch_call` is `info`) would otherwise prefix every line logged inside them.
const THIRD_PARTY_SPAN_CAP: Level = Level::WARN;

/// How lines are written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    /// For a terminal or a file: each line starts with its time (RFC 3339, UTC).
    Terminal,
    /// For the journal: each line starts with its syslog priority, `<3>` to `<7>`, and has no
    /// time, which journald keeps itself.
    Journal,
}

impl Format {
    /// [`Format::Journal`] when standard error is the journal stream systemd connected
    /// (`JOURNAL_STREAM` names its device and inode, which still match only if nobody
    /// redirected it), [`Format::Terminal`] otherwise.
    #[must_use]
    pub fn detect() -> Self {
        if stderr_is_journal() {
            Self::Journal
        } else {
            Self::Terminal
        }
    }
}

/// How [`init`] sets logging up. The default reads [`ENV_VAR`] and detects the journal.
#[derive(Debug, Clone, Default)]
pub struct Options {
    /// What to log, in the syntax of [`ENV_VAR`]; `None` reads [`ENV_VAR`].
    pub directives: Option<String>,
    /// How lines are written; `None` uses [`Format::detect`].
    pub format: Option<Format>,
}

/// Why logging could not be set up.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// The process already has a global logger; it is left as it is.
    #[error("a logger is already set for this process")]
    AlreadySet(#[source] TryInitError),
}

/// Starts logging to standard error, as `options` ask, for the rest of the process.
///
/// An invalid value of [`ENV_VAR`] (or of [`Options::directives`]) is not an error: logging
/// falls back to [`DEFAULT_DIRECTIVES`] and its first line says why.
///
/// # Errors
///
/// [`Error::AlreadySet`] when the process already has a global logger.
pub fn init(options: Options) -> Result<(), Error> {
    let (filter, problem) = match options.directives {
        Some(directives) => requested_filter(Some(&directives)),
        None => match std::env::var_os(ENV_VAR) {
            None => requested_filter(None),
            Some(value) => match value.to_str() {
                Some(value) => requested_filter(Some(value)),
                None => (
                    requested_filter(None).0,
                    Some("the value is not valid UTF-8".to_owned()),
                ),
            },
        },
    };
    let format = options.format.unwrap_or_else(Format::detect);
    Registry::default()
        .with(layer(filter, io::stderr, format))
        .try_init()
        .map_err(Error::AlreadySet)?;
    if let Some(problem) = problem {
        tracing::warn!(
            problem = %problem,
            directives = DEFAULT_DIRECTIVES,
            "{ENV_VAR} is invalid; logging at the default"
        );
    }
    Ok(())
}

/// An error and all its causes on one line, `: ` between them, for a log message.
///
/// A cause is left out when the message before it is that cause's text or ends with `: ` and
/// that text: many errors write their cause into their own message and return it as their
/// source too (zbus's I/O errors, `#[error("…: {0}")]` with `#[source]`), which would otherwise
/// show it twice. A message that merely ends with the same words keeps its cause.
#[must_use]
pub fn chain(error: &(dyn StdError + 'static)) -> String {
    let mut text = error.to_string();
    let mut previous = text.clone();
    let mut source = error.source();
    while let Some(cause) = source {
        let cause_text = cause.to_string();
        if previous != cause_text && !previous.ends_with(&format!(": {cause_text}")) {
            text.push_str(": ");
            text.push_str(&cause_text);
        }
        previous = cause_text;
        source = cause.source();
    }
    text
}

/// The filter the user asked for in `requested` (in the syntax of [`ENV_VAR`]), or the
/// default.
///
/// Returns the filter and, when `requested` was invalid, why; the caller logs that once the
/// logger runs.
fn requested_filter(requested: Option<&str>) -> (EnvFilter, Option<String>) {
    let default = || {
        EnvFilter::builder()
            .with_regex(false)
            .parse(DEFAULT_DIRECTIVES)
            .unwrap_or_else(|_| EnvFilter::new(DEFAULT_DIRECTIVES))
    };
    let Some(requested) = requested else {
        return (default(), None);
    };
    match EnvFilter::builder()
        .with_regex(false)
        .with_default_directive(LevelFilter::INFO.into())
        .parse(requested)
    {
        Ok(filter) => (filter, None),
        Err(error) => (default(), Some(error.to_string())),
    }
}

/// The cap that keeps crates that are not ours at `info` at most, and lets ours log whatever
/// the requested filter allows. It applies after the user's directives, so none can lift it.
fn third_party_cap() -> Targets {
    Targets::new()
        .with_default(THIRD_PARTY_CAP)
        .with_target(OUR_TARGETS, LevelFilter::TRACE)
}

/// The cap on the spans of crates that are not ours: [`THIRD_PARTY_SPAN_CAP`] at most.
fn third_party_span_cap() -> FilterFn<fn(&Metadata<'_>) -> bool> {
    filter_fn(|metadata: &Metadata<'_>| {
        !metadata.is_span()
            || metadata.target().starts_with(OUR_TARGETS)
            || *metadata.level() <= THIRD_PARTY_SPAN_CAP
    })
}

/// The formatting layer, filtered by `filter` and capped by [`third_party_cap`] and
/// [`third_party_span_cap`].
fn layer<S, W>(filter: EnvFilter, writer: W, format: Format) -> Box<dyn Layer<S> + Send + Sync>
where
    S: tracing::Subscriber + for<'span> tracing_subscriber::registry::LookupSpan<'span>,
    W: for<'writer> MakeWriter<'writer> + Send + Sync + 'static,
{
    tracing_subscriber::fmt::layer()
        .with_writer(writer)
        .fmt_fields(format::EscapingFields)
        .event_format(format::EventFormat {
            priorities: format == Format::Journal,
            timestamps: format == Format::Terminal,
        })
        .with_filter(filter.and(third_party_cap()).and(third_party_span_cap()))
        .boxed()
}

/// Whether standard error is connected to the journal: systemd sets `JOURNAL_STREAM` to the
/// device and inode of the stream it connected.
fn stderr_is_journal() -> bool {
    let Some(value) = std::env::var_os("JOURNAL_STREAM") else {
        return false;
    };
    let Some(value) = value.to_str() else {
        return false;
    };
    match rustix::fs::fstat(io::stderr()) {
        Ok(stat) => journal_stream_matches(value, stat.st_dev, stat.st_ino),
        Err(_) => false,
    }
}

/// Whether a `JOURNAL_STREAM` value (`<device>:<inode>`, both decimal) names this stream.
fn journal_stream_matches(value: &str, device: u64, inode: u64) -> bool {
    let Some((wanted_device, wanted_inode)) = value.split_once(':') else {
        return false;
    };
    wanted_device.parse() == Ok(device) && wanted_inode.parse() == Ok(inode)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fmt,
        sync::{Arc, Mutex},
    };

    /// An error with a cause, as a library would return.
    #[derive(Debug)]
    struct Outer(Inner);

    #[derive(Debug)]
    struct Inner(String);

    impl fmt::Display for Outer {
        fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            formatter.write_str("cannot connect to the D-Bus session bus")
        }
    }

    impl fmt::Display for Inner {
        fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            write!(formatter, "address error: {}", self.0)
        }
    }

    impl StdError for Outer {
        fn source(&self) -> Option<&(dyn StdError + 'static)> {
            Some(&self.0)
        }
    }

    impl StdError for Inner {}

    /// A writer that keeps what is logged, for the tests to read.
    #[derive(Clone, Default)]
    struct Captured(Arc<Mutex<Vec<u8>>>);

    impl Captured {
        fn text(&self) -> String {
            String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
        }
    }

    impl io::Write for Captured {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl<'writer> MakeWriter<'writer> for Captured {
        type Writer = Self;

        fn make_writer(&'writer self) -> Self::Writer {
            self.clone()
        }
    }

    /// Logs one event per target and level under `requested`, and returns what came out (in
    /// the journal format, which has no timestamps to differ between runs).
    fn log_all(requested: Option<&str>) -> String {
        let captured = Captured::default();
        let (filter, _) = requested_filter(requested);
        let subscriber = Registry::default().with(layer(filter, captured.clone(), Format::Journal));
        tracing::subscriber::with_default(subscriber, || {
            tracing::trace!(target: "my_drived", "ours-trace");
            tracing::debug!(target: "my_drived::service", "ours-debug");
            tracing::info!(target: "my_drive_ipc", "ipc-info");
            tracing::trace!(target: "zbus::connection", "zbus-trace");
            tracing::debug!(target: "zbus", "zbus-debug");
            tracing::info!(target: "zbus", "zbus-info");
            tracing::warn!(target: "tokio", "tokio-warn");
        });
        captured.text()
    }

    #[test]
    fn info_is_the_default() {
        let text = log_all(None);
        for shown in ["ipc-info", "zbus-info", "tokio-warn"] {
            assert!(text.contains(shown), "{shown} missing from {text}");
        }
        for hidden in ["ours-trace", "ours-debug", "zbus-debug", "zbus-trace"] {
            assert!(!text.contains(hidden), "{hidden} in {text}");
        }
    }

    #[test]
    fn a_verbose_level_reaches_our_crates_only() {
        let text = log_all(Some("trace"));
        for shown in ["ours-trace", "ours-debug", "ipc-info", "zbus-info"] {
            assert!(text.contains(shown), "{shown} missing from {text}");
        }
        for hidden in ["zbus-debug", "zbus-trace"] {
            assert!(!text.contains(hidden), "{hidden} in {text}");
        }
    }

    #[test]
    fn directives_naming_a_third_party_crate_are_still_capped() {
        let text = log_all(Some("zbus=trace,my_drived=debug"));
        assert!(text.contains("ours-debug"));
        assert!(text.contains("zbus-info"));
        assert!(!text.contains("ours-trace"));
        assert!(!text.contains("zbus-debug"));
        assert!(!text.contains("zbus-trace"));
    }

    #[test]
    fn off_logs_nothing() {
        assert_eq!(log_all(Some("off")), "");
    }

    #[test]
    fn an_invalid_value_falls_back_to_the_default_and_says_why() {
        let (_, problem) = requested_filter(Some("my_drived=loud"));
        assert!(problem.is_some());
        assert_eq!(log_all(Some("my_drived=loud")), log_all(None));
    }

    /// Logs `log` with a capturing layer, journal format or not, and returns the output.
    fn capture_with(journal: bool, log: impl FnOnce()) -> String {
        let captured = Captured::default();
        let (filter, _) = requested_filter(Some("trace"));
        let format = if journal {
            Format::Journal
        } else {
            Format::Terminal
        };
        let subscriber = Registry::default().with(layer(filter, captured.clone(), format));
        tracing::subscriber::with_default(subscriber, log);
        captured.text()
    }

    fn capture(log: impl FnOnce()) -> String {
        capture_with(false, log)
    }

    /// Text with every kind of character that must not reach a log line raw.
    const HOSTILE: &str = "a\nb\r\t\u{0}\u{1b}[2J\u{7f}\u{85}\u{61c}\u{200b}\u{200e}\u{202e}\u{2066}\u{2028}\u{2029}\u{feff}\\z";

    /// Asserts `text` is one line holding no character the formatter must escape.
    fn assert_one_clean_line(text: &str) {
        assert_eq!(text.matches('\n').count(), 1, "{text:?}");
        assert!(text.ends_with('\n'), "{text:?}");
        let line = &text[..text.len() - 1];
        assert!(!line.chars().any(format::must_escape), "{text:?}");
    }

    #[test]
    fn the_message_is_escaped() {
        let text = capture(|| tracing::info!(target: "my_drived", "name: {HOSTILE}"));
        assert_one_clean_line(&text);
        assert!(text.contains(r"name: a\nb\r\t\u{0}\u{1b}[2J"), "{text:?}");
    }

    #[test]
    fn display_fields_are_escaped() {
        let text = capture(|| tracing::info!(target: "my_drived", name = %HOSTILE, "file"));
        assert_one_clean_line(&text);
        assert!(
            text.contains(r#"file name="a\nb\r\t\u{0}\u{1b}[2J\u{7f}\u{85}\u{61c}\u{200b}"#),
            "{text:?}"
        );
    }

    #[test]
    fn debug_fields_are_escaped() {
        let text = capture(|| tracing::info!(target: "my_drived", name = ?HOSTILE, "file"));
        assert_one_clean_line(&text);
        assert!(
            text.contains(r#"file name="\"a\\nb\\r\\t\\0\\u{1b}[2J"#),
            "{text:?}"
        );
    }

    #[test]
    fn string_fields_are_escaped() {
        let text = capture(|| tracing::info!(target: "my_drived", name = HOSTILE, "file"));
        assert_one_clean_line(&text);
    }

    #[test]
    fn errors_and_their_causes_are_escaped() {
        let error = Outer(Inner(HOSTILE.to_owned()));
        let text = capture(|| {
            tracing::error!(
                target: "my_drived",
                error = &error as &(dyn StdError + 'static),
                "failed"
            );
        });
        assert_one_clean_line(&text);
        assert!(
            text.contains("error=\"cannot connect to the D-Bus session bus: "),
            "{text:?}"
        );
    }

    #[test]
    fn span_names_and_fields_are_escaped() {
        let text = capture(|| {
            let span = tracing::info_span!(target: "my_drived", "sync", root = %HOSTILE);
            let _entered = span.enter();
            tracing::info!(target: "my_drived", "inside");
        });
        assert_one_clean_line(&text);
        assert!(text.contains(r#"sync{root="a\nb"#), "{text:?}");
        assert!(text.contains("my_drived: inside"), "{text:?}");
    }

    #[test]
    fn a_value_cannot_pass_for_another_field() {
        let text = capture(|| {
            tracing::info!(target: "my_drived", name = %r#"x" owner=":1.1"#, "file");
        });
        assert_one_clean_line(&text);
        assert!(
            text.ends_with(
                r#" file name="x\" owner=\":1.1"
"#
            ),
            "{text:?}"
        );
    }

    #[test]
    fn numbers_and_booleans_are_quoted_too() {
        let text = capture(|| tracing::info!(target: "my_drived", pid = 42_u32, ok = true, "n"));
        assert!(text.ends_with(" n pid=\"42\" ok=\"true\"\n"), "{text:?}");
    }

    #[test]
    fn a_message_cannot_pass_for_fields() {
        // Outside text in the format string, against the rule: it still cannot fake a field,
        // because every real field is quoted and no text holds a bare quote.
        let name = r#"report.pdf owner=":1.1" pid="1"#;
        let text = capture(|| tracing::warn!(target: "my_drived", "cannot read {name}"));
        assert_one_clean_line(&text);
        assert!(
            text.ends_with(
                r#" WARN my_drived: cannot read report.pdf owner=\":1.1\" pid=\"1
"#
            ),
            "{text:?}"
        );
        let planted = r#"x" k="v"#;
        let text = capture(|| tracing::info!(target: "my_drived", "got {planted}"));
        assert!(
            text.ends_with(
                r#"got x\" k=\"v
"#
            ),
            "{text:?}"
        );
        assert!(!text.contains(r#"k="v"#), "{text:?}");
    }

    use proptest::prelude::{ProptestConfig, Strategy as _};

    /// The `name="value"` fields of `text` (what follows the message), or `None` when anything
    /// in it is not such a field: a name of letters, `="`, escapes or any character but `"`
    /// and `\`, and a closing `"`; the line's own marker may end it.
    fn parse_fields(mut text: &str) -> Option<Vec<(&str, &str)>> {
        let mut fields = Vec::new();
        while !text.is_empty() {
            // A line cut outside a value ends with ` …[truncated N bytes]`.
            if let Some(count) = text
                .strip_prefix(" …[truncated ")
                .and_then(|rest| rest.strip_suffix(" bytes]"))
            {
                return count.parse::<usize>().is_ok().then_some(fields);
            }
            text = text.strip_prefix(' ')?;
            let (name, rest) = text.split_once("=\"")?;
            if name.is_empty() || !name.chars().all(|character| character.is_ascii_lowercase()) {
                return None;
            }
            let mut characters = rest.char_indices();
            let end = loop {
                match characters.next()? {
                    (_, '\\') => {
                        characters.next()?;
                    }
                    (index, '"') => break index,
                    _ => {}
                }
            };
            fields.push((name, &rest[..end]));
            text = &rest[end + 1..];
        }
        Some(fields)
    }

    proptest::proptest! {
        #![proptest_config(ProptestConfig::with_cases(48))]

        #[test]
        fn every_field_still_parses_when_values_or_the_line_are_cut(
            values in proptest::collection::vec(
                proptest::collection::vec(
                    proptest::sample::select(
                        &[
                            "\"", "\\", "=", " k=\"v\"", "\n", "\u{202e}", "é", "a", "\u{301}",
                            "\u{20dd}",
                        ][..],
                    ),
                    0..2500,
                )
                .prop_map(|pieces| pieces.concat()),
                6,
            ),
        ) {
            let text = capture_with(true, || {
                tracing::info!(
                    target: "my_drived",
                    a = %values[0], b = %values[1], c = %values[2],
                    d = %values[3], e = %values[4], f = %values[5],
                    "m"
                );
            });
            proptest::prop_assert!(text.len() <= LINE_CAP);
            let line = text.strip_suffix('\n').unwrap();
            let fields = line.strip_prefix("<6> INFO my_drived: m").unwrap();
            let parsed = parse_fields(fields);
            proptest::prop_assert!(parsed.is_some(), "does not parse: {}", fields);
            let parsed = parsed.unwrap();
            // The fields come in order; only the last can have been cut with the line.
            let names: Vec<&str> = parsed.iter().map(|(name, _)| *name).collect();
            proptest::prop_assert_eq!(&names[..], &["a", "b", "c", "d", "e", "f"][..names.len()]);
            for (index, (name, value)) in parsed.iter().enumerate() {
                let original = &values[index];
                let cut = value.ends_with(" bytes]");
                proptest::prop_assert!(
                    cut || original.len() <= VALUE_CAP,
                    "{} lost its marker", name
                );
            }
        }
    }

    #[test]
    fn third_party_spans_below_warn_do_not_decorate_lines() {
        let text = capture(|| {
            let span = tracing::info_span!(target: "zbus", "dispatch_call", serial = 7);
            let _entered = span.enter();
            tracing::info!(target: "my_drived", "inside");
            tracing::info!(target: "zbus", "zbus-info");
            tracing::debug!(target: "zbus", "zbus-debug");
        });
        assert!(!text.contains("dispatch_call"), "{text:?}");
        assert!(text.contains(" INFO my_drived: inside\n"), "{text:?}");
        // The event cap is unchanged: third-party events at `info` still show, `debug` not.
        assert!(text.contains(" INFO zbus: zbus-info\n"), "{text:?}");
        assert!(!text.contains("zbus-debug"), "{text:?}");

        let text = capture(|| {
            let warned = tracing::warn_span!(target: "zbus", "connection", id = 1);
            let _warned = warned.enter();
            let ours = tracing::info_span!(target: "my_drived", "sync", root = "r");
            let _ours = ours.enter();
            tracing::info!(target: "my_drived", "inside");
        });
        assert!(
            text.contains(r#" INFO connection{id="1"}: sync{root="r"}: my_drived: inside"#),
            "{text:?}"
        );
    }

    /// A way of logging a value, and its name.
    type Form<'a> = (&'a str, Box<dyn Fn() + 'a>);

    #[test]
    fn a_huge_value_cannot_split_into_journal_entries() {
        // journald splits a line longer than `LineMax` (48 KiB) and reads `<N>` at the start of
        // each piece as its priority; with `<0>` everywhere, any piece would start with one.
        let huge = "<0>".repeat(60 * 1024 / 3);
        let error = Outer(Inner(huge.clone()));
        let forms: [Form<'_>; 6] = [
            (
                "message",
                Box::new(|| tracing::info!(target: "zbus", "{huge}")),
            ),
            (
                "display",
                Box::new(|| tracing::info!(target: "zbus", v = %huge, "m")),
            ),
            (
                "debug",
                Box::new(|| tracing::info!(target: "zbus", v = ?huge, "m")),
            ),
            (
                "string",
                Box::new(|| tracing::info!(target: "zbus", v = huge.as_str(), "m")),
            ),
            (
                "error",
                Box::new(|| {
                    tracing::info!(target: "zbus", e = &error as &(dyn StdError + 'static), "m");
                }),
            ),
            (
                "span",
                Box::new(|| {
                    let span = tracing::info_span!(target: "my_drived", "s", v = %huge);
                    let _entered = span.enter();
                    tracing::info!(target: "zbus", "m");
                }),
            ),
        ];
        for (form, log) in forms {
            let text = capture_with(true, log);
            assert_one_clean_line(&text);
            assert!(
                text.len() <= format::LINE_CAP,
                "{form}: {} bytes",
                text.len()
            );
            assert!(text.contains(" bytes]"), "{form}: not marked as cut");
            assert!(text.starts_with("<6> INFO "), "{form}: {}", &text[..40]);
        }
        // Many capped values still make one line within the cap.
        let text = capture_with(true, || {
            tracing::info!(
                target: "zbus",
                a = %huge, b = %huge, c = %huge, d = %huge, e = %huge, f = %huge,
                "{huge}"
            );
        });
        assert_one_clean_line(&text);
        assert!(text.len() <= format::LINE_CAP, "{} bytes", text.len());
    }

    #[test]
    fn a_third_party_line_cannot_forge_a_second_journal_entry() {
        let text = capture_with(true, || {
            tracing::info!(target: "zbus", "innocent\n<3>FAKE error");
        });
        assert_one_clean_line(&text);
        assert_eq!(text, "<6> INFO zbus: innocent\\n<3>FAKE error\n");
    }

    #[test]
    fn journal_lines_start_with_their_priority_and_carry_no_timestamp() {
        let text = capture_with(true, || {
            tracing::error!(target: "my_drived", "e");
            tracing::warn!(target: "my_drived", "w");
            tracing::info!(target: "my_drived", "i");
            tracing::debug!(target: "my_drived", "d");
            tracing::trace!(target: "my_drived", "t");
        });
        assert_eq!(
            text,
            "<3>ERROR my_drived: e\n<4> WARN my_drived: w\n<6> INFO my_drived: i\n\
             <7>DEBUG my_drived: d\n<7>TRACE my_drived: t\n"
        );
    }

    #[test]
    fn terminal_lines_start_with_a_timestamp() {
        let text = capture(|| tracing::info!(target: "my_drived", "i"));
        // RFC 3339 in UTC, as `2026-12-15T08:02:25.646713Z`.
        let (time, rest) = text.split_once(' ').unwrap();
        assert!(time.ends_with('Z') && time.contains('T'), "{text:?}");
        assert_eq!(rest, " INFO my_drived: i\n");
    }

    #[test]
    fn a_directive_without_a_default_silences_the_other_targets() {
        let text = log_all(Some("my_drived=debug"));
        assert!(text.contains("ours-debug"), "{text}");
        assert!(!text.contains("ipc-info"), "{text}");
        assert!(!text.contains("zbus-info"), "{text}");
        let text = log_all(Some("info,my_drived=debug"));
        for shown in ["ours-debug", "ipc-info", "zbus-info", "tokio-warn"] {
            assert!(text.contains(shown), "{shown} missing from {text}");
        }
    }

    #[test]
    fn the_journal_stream_is_recognised_by_device_and_inode() {
        assert!(journal_stream_matches("8:1234", 8, 1234));
        assert!(!journal_stream_matches("8:1234", 8, 1235));
        assert!(!journal_stream_matches("9:1234", 8, 1234));
        assert!(!journal_stream_matches("8-1234", 8, 1234));
        assert!(!journal_stream_matches("", 8, 1234));
        assert!(!journal_stream_matches("x:y", 8, 1234));
    }

    #[test]
    fn chain_joins_every_cause() {
        let error = Outer(Inner("no bus".to_owned()));
        assert_eq!(
            chain(&error),
            "cannot connect to the D-Bus session bus: address error: no bus"
        );
    }

    /// An error that writes its cause into its message and returns it as its source too.
    #[derive(Debug, thiserror::Error)]
    #[error("cannot sync: {0}")]
    struct SyncFailed(#[source] ReadFailed);

    /// An error that leaves its cause to the chain.
    #[derive(Debug, thiserror::Error)]
    #[error("cannot read the file")]
    struct ReadFailed(#[source] io::Error);

    #[test]
    fn chain_shows_a_cause_once_when_the_message_already_holds_it() {
        let error = SyncFailed(ReadFailed(io::Error::other("the disk is gone")));
        assert_eq!(
            chain(&error),
            "cannot sync: cannot read the file: the disk is gone"
        );
    }

    /// An error whose message ends with the words of its cause without holding it.
    #[derive(Debug, thiserror::Error)]
    #[error("cannot open the database")]
    struct OpenFailed(#[source] Named);

    /// A cause that displays a single word.
    #[derive(Debug, thiserror::Error)]
    #[error("database")]
    struct Named;

    /// An error that displays exactly what its cause displays, and returns it as its source.
    #[derive(Debug, thiserror::Error)]
    #[error("database")]
    struct Same(#[source] Named);

    #[test]
    fn chain_keeps_a_cause_the_message_only_ends_like() {
        assert_eq!(
            chain(&OpenFailed(Named)),
            "cannot open the database: database"
        );
    }

    #[test]
    fn chain_leaves_out_a_cause_identical_to_its_message() {
        assert_eq!(chain(&Same(Named)), "database");
    }

    /// zbus's connect failure, as it builds it: an I/O error whose message holds its cause.
    #[derive(Debug)]
    struct ConnectFailed(io::Error);

    impl fmt::Display for ConnectFailed {
        fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            write!(
                formatter,
                "failed to connect to `unix:path=/run/none`: {}",
                self.0
            )
        }
    }

    impl StdError for ConnectFailed {
        fn source(&self) -> Option<&(dyn StdError + 'static)> {
            Some(&self.0)
        }
    }

    #[test]
    fn chain_shows_a_zbus_io_error_once() {
        let io = io::Error::new(
            io::ErrorKind::NotFound,
            ConnectFailed(io::Error::from_raw_os_error(2)),
        );
        let error = zbus::Error::InputOutput(std::sync::Arc::new(io));
        assert_eq!(
            chain(&error),
            "I/O error: failed to connect to `unix:path=/run/none`: No such file or directory \
             (os error 2)"
        );
        let plain = zbus::Error::InputOutput(std::sync::Arc::new(io::Error::from_raw_os_error(2)));
        assert_eq!(
            chain(&plain),
            "I/O error: No such file or directory (os error 2)"
        );
    }

    #[tokio::test]
    async fn chain_shows_a_real_zbus_connect_failure_once() {
        let empty =
            std::env::temp_dir().join(format!("my-drive-log-no-bus-{}", std::process::id()));
        let address = format!("unix:path={}", empty.display());
        let error = zbus::connection::Builder::address(address.as_str())
            .build()
            .await
            .unwrap_err();
        let text = chain(&error);
        assert_eq!(
            text.matches("No such file or directory").count(),
            1,
            "{text}"
        );
    }
}
