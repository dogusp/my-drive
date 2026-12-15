//! Escaping of the values the test bus writes into its configuration and service files.

use std::fmt::Write as _;

/// Escapes a value for a D-Bus address (`unix:path=<value>`), as the D-Bus specification says:
/// every byte outside `[-0-9A-Za-z_/.\*]` becomes `%` and two hexadecimal digits.
pub(crate) fn address_value(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'/' | b'.' | b'\\' | b'*')
        {
            escaped.push(char::from(byte));
        } else {
            // Writing to a `String` cannot fail.
            let _ = write!(escaped, "%{byte:02x}");
        }
    }
    escaped
}

/// Escapes text for an XML element's content or an attribute value.
pub(crate) fn xml_text(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len());
    for character in value.chars() {
        match character {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&apos;"),
            other => escaped.push(other),
        }
    }
    escaped
}

/// Quotes one argument for a service file's `Exec=` line, which the bus splits like a POSIX
/// shell: the whole argument in single quotes, each `'` written as `'\''`.
pub(crate) fn exec_argument(value: &str) -> String {
    format!("'{}'", value.replace('\'', r"'\''"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    /// The reverse of [`address_value`], as the bus reads it.
    fn unescape_address_value(value: &str) -> Vec<u8> {
        let bytes = value.as_bytes();
        let mut out = Vec::new();
        let mut index = 0;
        while index < bytes.len() {
            if bytes[index] == b'%' {
                let hex = std::str::from_utf8(&bytes[index + 1..index + 3]).unwrap();
                out.push(u8::from_str_radix(hex, 16).unwrap());
                index += 3;
            } else {
                out.push(bytes[index]);
                index += 1;
            }
        }
        out
    }

    /// The reverse of [`xml_text`] for the five entities it writes.
    fn unescape_xml(value: &str) -> String {
        value
            .replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&quot;", "\"")
            .replace("&apos;", "'")
            .replace("&amp;", "&")
    }

    /// The reverse of [`exec_argument`]: a POSIX shell's reading of single-quoted text and
    /// backslash-escaped characters outside quotes.
    fn unquote_exec(value: &str) -> Vec<String> {
        let mut words = Vec::new();
        let mut word: Option<String> = None;
        let mut chars = value.chars();
        while let Some(character) = chars.next() {
            match character {
                '\'' => {
                    let current = word.get_or_insert_with(String::new);
                    for inner in chars.by_ref() {
                        if inner == '\'' {
                            break;
                        }
                        current.push(inner);
                    }
                }
                '\\' => {
                    let escaped = chars.next().unwrap();
                    word.get_or_insert_with(String::new).push(escaped);
                }
                ' ' => {
                    if let Some(done) = word.take() {
                        words.push(done);
                    }
                }
                other => word.get_or_insert_with(String::new).push(other),
            }
        }
        words.extend(word);
        words
    }

    #[test]
    fn address_values_keep_safe_bytes_and_escape_the_rest() {
        assert_eq!(address_value("/tmp/x-y_z.1*\\"), "/tmp/x-y_z.1*\\");
        assert_eq!(address_value("/a b,c=d;é"), "/a%20b%2cc%3dd%3b%c3%a9");
    }

    #[test]
    fn xml_text_escapes_markup() {
        assert_eq!(
            xml_text(r#"<a href="x">&'"#),
            "&lt;a href=&quot;x&quot;&gt;&amp;&apos;"
        );
    }

    #[test]
    fn exec_arguments_survive_quotes_and_spaces() {
        assert_eq!(exec_argument("/a b/it's"), r"'/a b/it'\''s'");
        assert_eq!(unquote_exec(&exec_argument("/a b/it's")), vec!["/a b/it's"]);
    }

    proptest! {
        #[test]
        fn address_values_round_trip_and_use_only_safe_bytes(value in any::<String>()) {
            let escaped = address_value(&value);
            prop_assert!(escaped.bytes().all(|byte| byte.is_ascii_alphanumeric()
                || matches!(byte, b'-' | b'_' | b'/' | b'.' | b'\\' | b'*' | b'%')));
            prop_assert_eq!(unescape_address_value(&escaped), value.as_bytes());
        }

        #[test]
        fn xml_text_round_trips_and_leaves_no_markup(value in any::<String>()) {
            let escaped = xml_text(&value);
            prop_assert!(!escaped.contains(['<', '>', '"', '\'']));
            prop_assert_eq!(unescape_xml(&escaped), value);
        }

        #[test]
        fn exec_arguments_are_one_word(value in "[^\n\r]*") {
            prop_assert_eq!(unquote_exec(&exec_argument(&value)), vec![value]);
        }
    }
}
