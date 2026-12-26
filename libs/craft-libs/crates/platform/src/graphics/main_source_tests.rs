//! The sources a test of an app may hand over, with the `main` the suite's apps have.

use super::main_answers_first;

const FIRST: &str = "let opengl = answer_opengl_probe();";

#[test]
fn every_signature_of_the_suite_is_found() {
    for signature in [
        "fn main() -> ExitCode",
        "fn main() -> std::process::ExitCode",
        "fn main() -> eframe::Result",
        "fn main() -> eframe::Result<()>",
        "fn main()",
        "pub fn main()",
        "fn  main ( )\n",
        "/// Parses the command line.\n#[allow(clippy::too_many_lines)]\nfn main() -> eframe::Result",
        "#[cfg(not(target_arch = \"wasm32\"))]\nfn main() -> eframe::Result",
        "fn main() -> Result<(), Box<dyn std::error::Error + 'static>>",
        "fn main() -> ExitCode\nwhere\n    (): Sized,\n",
    ] {
        let source = format!("#![forbid(unsafe_code)]\nuse a::{{b, c}};\n\n{signature} {{\n    {FIRST}\n    run()\n}}\n");
        assert_eq!(main_answers_first(&source), Ok(()), "{source}");
        assert_eq!(main_answers_first(&source.replace('\n', "\r\n")), Ok(()), "{source}");
        let late = source.replace(FIRST, &format!("let logger = logging::install();\n    {FIRST}"));
        let error = main_answers_first(&late).expect_err(&late);
        assert!(error.ends_with("begins with `let logger = logging::install();`"), "{error}");
    }
}

#[test]
fn the_call_is_written_in_more_than_one_way() {
    for (first, right) in [
        ("let opengl = craft_platform::graphics::answer_opengl_probe();", true),
        ("let opengl = ::craft_platform::graphics::answer_opengl_probe();", true),
        ("let opengl: OpenGlProbe = graphics::answer_opengl_probe();", true),
        ("let probe =\n        answer_opengl_probe();", true),
        ("// First of all; not `let x = 1;`.\n    /* nor /* this */ { */\n    let opengl = answer_opengl_probe();", true),
        // Thrown away: the app would try nothing.
        ("let _ = answer_opengl_probe();", false),
        ("answer_opengl_probe();", false),
        // Something else runs, or may run, before it.
        ("let opengl = { log(); answer_opengl_probe() };", false),
        ("let opengl = started().then(answer_opengl_probe());", false),
        ("let opengl = log() + answer_opengl_probe();", false),
        ("if late() { let opengl = answer_opengl_probe(); }", false),
        ("#[cfg(windows)]\n    let opengl = answer_opengl_probe();", false),
        // Another function.
        ("let opengl = do_not_answer_opengl_probe();", false),
        ("let opengl = answer_opengl_probe;", false),
        ("letter = answer_opengl_probe();", false),
        // Not there, or not code.
        ("", false),
        ("// let opengl = answer_opengl_probe();\n    run();", false),
        ("/* let opengl = answer_opengl_probe(); */ run();", false),
        ("print(\"let opengl = answer_opengl_probe();\");", false),
    ] {
        let source = format!("fn main() {{\n    {first}\n}}\n");
        assert_eq!(main_answers_first(&source).is_ok(), right, "{source}: {:?}", main_answers_first(&source));
    }
}

#[test]
fn only_the_programs_own_main_counts() {
    let other = "fn run() {\n    let opengl = answer_opengl_probe();\n}\n";
    let good = format!("fn main() {{ {FIRST} run(); }}\n");
    let late = "fn main() { run(); let opengl = answer_opengl_probe(); }\n";
    for before in [
        "",
        other,
        "mod windows {\n    pub fn main() { late(); }\n}\n",
        "// fn main() { late(); }\n",
        "/* fn main() { /* { */ late(); } */\n",
        "const HELP: &str = \"fn main() { late(); } \\\" { \\\\\";\n",
        "const HELP: &str = r#\"fn main() { \"late\"(); }\"#;\n",
        "const HELP: &[u8] = br\"{ \\\";\n",
        "const BRACES: [char; 4] = ['{', '\\'', '\"', '\\u{7b}'];\n",
        "fn borrowed<'a>(text: &'a str) -> &'a str { text }\n",
        "fn main_window() { late(); }\nfn domain() { late(); }\n",
        "const NAME: &str = \"ação {\";\n",
    ] {
        let source = format!("{before}{good}");
        assert_eq!(main_answers_first(&source), Ok(()), "{source}");
        assert!(main_answers_first(&format!("{before}{late}")).is_err(), "{before}{late}");
        // The test that calls this has the text of a `main` in no string that counts.
        let source = format!("{before}{late}#[test]\nfn first() {{ assert(\"fn main() {{ {FIRST}\"); }}\n");
        assert!(main_answers_first(&source).is_err(), "{source}");
    }
    for without in ["", other, "// fn main() {}", "fn main_window() {}", "mod inner { fn main() { let opengl = answer_opengl_probe(); } }"] {
        assert_eq!(main_answers_first(without), Err("there is no `fn main` in this source".into()), "{without}");
    }
    assert!(main_answers_first(&format!("#[cfg(windows)]\n{good}#[cfg(not(windows))]\n{late}")).is_err(), "one of two");
    assert_eq!(main_answers_first(&format!("#[cfg(windows)]\n{good}#[cfg(not(windows))]\n{good}")), Ok(()));
}

#[test]
fn a_source_that_ends_in_the_middle_is_no_answer() {
    let whole = format!("const A: &str = r#\"x\"#; /* x */ const B: char = 'x'; fn main() {{ {FIRST} }}");
    for length in 0..whole.len() - 2 {
        assert!(main_answers_first(&whole[..length]).is_err(), "{}", &whole[..length]);
    }
    assert_eq!(main_answers_first(&whole), Ok(()));
}
