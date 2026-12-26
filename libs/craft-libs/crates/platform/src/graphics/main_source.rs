//! Whether an app answers the OpenGL probe before anything else, read in the source of its `main`: the
//! one thing [`OpenGlProbe`](super::OpenGlProbe) can't promise by itself.

/// For a test in each app that calls [`answer_opengl_probe`](super::answer_opengl_probe), beside its `main`:
///
/// ```ignore
/// #[test]
/// fn main_answers_the_opengl_probe_first() {
///     assert_eq!(craft_platform::graphics::main_answers_first(include_str!("main.rs")), Ok(()));
/// }
/// ```
///
/// `source` is the file with the program's `fn main`. Whatever `main` does before that call, the copy of
/// the app that tries the OpenGL driver does too, so its first statement has to be
/// `let opengl = answer_opengl_probe();`, with any name and with or without the path of the function.
/// Comments and strings count for nothing, and so does a `main` inside another item. In a file with more
/// than one (each with its `#[cfg]`), all of them have to begin like that. The error says what is wrong.
///
/// It reads text and resolves nothing. A function of the same name from somewhere else passes. Rare forms
/// that would be right are refused: a `let mut`, or a `use` inside `main` before the call, with the line
/// found in the error, and a `main` inside a macro such as `cfg_if!`, as if there were none.
pub fn main_answers_first(source: &str) -> Result<(), String> {
    let code = code(source);
    let bodies = main_bodies(&code);
    if bodies.is_empty() {
        return Err("there is no `fn main` in this source".into());
    }
    bodies.into_iter().try_for_each(|body| {
        // Up to its `;`, or to the first block or the end of `main` when that comes before.
        let first = body.split_inclusive([';', '{', '}']).next().unwrap_or_default();
        if answers(first) {
            return Ok(());
        }
        let first = first.split_whitespace().collect::<Vec<_>>().join(" ");
        Err(format!("`main` has to begin with `let opengl = answer_opengl_probe();`, and begins with `{first}`"))
    })
}

/// Whether `statement` is `let <name> = <path>answer_opengl_probe();`.
fn answers(statement: &str) -> bool {
    let binding = statement.trim_start().strip_prefix("let").filter(|rest| rest.starts_with(char::is_whitespace));
    let Some((name, call)) = binding.and_then(|binding| binding.strip_suffix(';')).and_then(|binding| binding.split_once('=')) else {
        return false;
    };
    // The type may be written out.
    let name = name.split(':').next().unwrap_or_default().trim();
    let call: String = call.split_whitespace().collect();
    let path = call.strip_suffix("answer_opengl_probe()");
    // `_` would throw the proof away.
    name != "_"
        && !name.is_empty()
        && name.chars().all(is_name)
        && path.is_some_and(|path| path.is_empty() || (path.ends_with("::") && path.chars().all(|c| c == ':' || is_name(c))))
}

fn is_name(c: char) -> bool {
    c == '_' || c.is_alphanumeric()
}

/// What follows the `{` of each `fn main` of `code` that is inside no other item.
fn main_bodies(code: &str) -> Vec<&str> {
    let mut bodies = Vec::new();
    let mut depth = 0_usize;
    // The word before the one being read, and whether `fn main` came and its `{` did not.
    let (mut before, mut in_header) = ("", false);
    let mut word_start = None;
    for (place, c) in code.char_indices().chain([(code.len(), ' ')]) {
        if is_name(c) {
            word_start.get_or_insert(place);
            continue;
        }
        if let Some(start) = word_start.take() {
            let word = code.get(start..place).unwrap_or_default();
            in_header |= depth == 0 && before == "fn" && word == "main";
            before = word;
        } else if !c.is_whitespace() {
            before = "";
        }
        match c {
            '{' => {
                if std::mem::take(&mut in_header) {
                    bodies.push(code.get(place + 1..).unwrap_or_default());
                }
                depth += 1;
            }
            '}' => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    bodies
}

/// `source` with each comment, string and character turned into a space.
fn code(source: &str) -> String {
    let mut code = String::with_capacity(source.len());
    let mut rest = source;
    while let Some(c) = rest.chars().next() {
        let in_a_word = code.chars().next_back().is_some_and(is_name);
        let skipped = comment(rest).or_else(|| if in_a_word { None } else { raw_string(rest) }).or_else(|| quoted(rest));
        let taken = skipped.unwrap_or(c.len_utf8());
        code.push(if skipped.is_some() { ' ' } else { c });
        rest = rest.get(taken..).unwrap_or_default();
    }
    code
}

/// The length of the comment `text` begins with, if it does.
fn comment(text: &str) -> Option<usize> {
    if text.starts_with("//") {
        return Some(text.find('\n').unwrap_or(text.len()));
    }
    if !text.starts_with("/*") {
        return None;
    }
    let (mut depth, mut at) = (0_usize, 0);
    while let Some(rest) = text.get(at..).filter(|rest| !rest.is_empty()) {
        if rest.starts_with("/*") {
            (depth, at) = (depth + 1, at + 2);
        } else if rest.starts_with("*/") {
            (depth, at) = (depth - 1, at + 2);
            if depth == 0 {
                return Some(at);
            }
        } else {
            at += rest.chars().next().map_or(1, char::len_utf8);
        }
    }
    Some(text.len())
}

/// The length of the raw string (`r"…"`, `br#"…"#`, `cr"…"`) `text` begins with, if it does.
fn raw_string(text: &str) -> Option<usize> {
    let marks = ["r", "br", "cr"].into_iter().find_map(|prefix| {
        let marked = text.strip_prefix(prefix)?;
        marked.trim_start_matches('#').starts_with('"').then_some(marked)
    })?;
    let hashes = marks.len() - marks.trim_start_matches('#').len();
    let start = text.len() - marks.len() + hashes + 1;
    let end = format!("\"{}", "#".repeat(hashes));
    let content = text.get(start..)?;
    Some(content.find(&end).map_or(text.len(), |length| start + length + end.len()))
}

/// The length of the string or character `text` begins with, if it does. A lifetime is neither.
fn quoted(text: &str) -> Option<usize> {
    let quote = text.chars().next().filter(|c| matches!(c, '"' | '\''))?;
    if quote == '\'' {
        let mut inside = text.chars().skip(1);
        if inside.next()? != '\\' && inside.next()? != '\'' {
            return None;
        }
    }
    let mut escaped = false;
    for (place, c) in text.char_indices().skip(1) {
        if escaped {
            escaped = false;
        } else if c == '\\' {
            escaped = true;
        } else if c == quote {
            return Some(place + 1);
        }
    }
    Some(text.len())
}
