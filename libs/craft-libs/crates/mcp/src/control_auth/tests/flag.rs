//! `--control-token VALUE`.

use super::super::{NOT_SHOWN, TOKEN_FILE_FLAG, TOKEN_FLAG, option_name, take_token_flag};
use super::test_token;

fn args(a: &[&str]) -> Vec<String> {
    a.iter().map(|s| (*s).to_string()).collect()
}

#[test]
fn the_flag_and_its_value_are_taken_out() {
    let (token, rest) = take_token_flag(args(&["--control", "0", "--control-token", "0123456789abcdef", "a.pptx"])).unwrap();
    assert_eq!(token.unwrap().as_str(), "0123456789abcdef");
    assert_eq!(rest, args(&["--control", "0", "a.pptx"]));
}

#[test]
fn the_equals_form_works_too() {
    let (token, rest) = take_token_flag(args(&["--control-token=0123456789abcdef"])).unwrap();
    assert_eq!(token.unwrap().as_str(), "0123456789abcdef");
    assert!(rest.is_empty());
}

#[test]
fn no_flag_is_no_token() {
    let (token, rest) = take_token_flag(args(&["--sample", "a.pptx"])).unwrap();
    assert!(token.is_none());
    assert_eq!(rest, args(&["--sample", "a.pptx"]));
}

#[test]
fn a_missing_value_is_an_error_not_a_random_token() {
    assert!(take_token_flag(args(&["--control-token"])).is_err());
    assert!(take_token_flag(args(&["--control-token="])).is_err());
}

#[test]
fn the_next_flag_is_not_swallowed_as_the_value() {
    let e = take_token_flag(args(&["--control-token", "--sample-0123456789"])).unwrap_err();
    assert!(e.contains("--control-token"), "{e}");
}

#[test]
fn a_short_value_or_a_second_flag_is_an_error() {
    assert!(take_token_flag(args(&["--control-token", "short"])).is_err());
    assert!(take_token_flag(args(&["--control-token", "0123456789abcdef", "--control-token", "0123456789abcdef"])).is_err());
}

#[test]
fn arguments_after_a_bare_double_dash_are_left_alone() {
    let (token, rest) = take_token_flag(args(&["--", "--control-token", "x"])).unwrap();
    assert!(token.is_none());
    assert_eq!(rest, args(&["--", "--control-token", "x"]));
}

#[test]
fn an_error_never_repeats_the_value() {
    for raw in [&["--control-token=--my-secret-token-0123456789"][..], &["--control-token", "--my-secret-token-0123456789"][..]] {
        let e = take_token_flag(args(raw)).unwrap_err();
        assert!(!e.contains("my-secret-token"), "{e}");
    }
}

#[test]
fn an_unknown_option_is_named_without_what_is_stuck_to_it() {
    let secret = test_token();
    let secret = secret.as_str();
    for name in ["--control-token", "--control-token-file", "--bogus", "--x2_y", "-t"] {
        for between in ["=", " ", ":", "\t", "\n", "\r\n", ",", "\u{a0}", "é", "\"", "= "] {
            assert!(option_name(&format!("{name}{between}{secret}")) == name, "{name} {between:?}");
        }
        assert_eq!(option_name(name), name);
    }
}

#[test]
fn a_token_stuck_to_its_flag_with_nothing_between_is_cut_too() {
    let secret = test_token();
    let secret = secret.as_str();
    assert_eq!(option_name("--control-token-ab+cdefghijklmnopq"), TOKEN_FLAG, "not even its first letters");
    for flag in [
        TOKEN_FLAG,
        TOKEN_FILE_FLAG,
        "-control-token",
        "--Control-Token",
        "--control_token",
        "--controltoken",
        "--control_token_file",
        "--controltokenfile",
        "--CONTROL-tokenFile",
    ] {
        for between in ["", "-", "_"] {
            assert!(option_name(&format!("{flag}{between}{secret}")) == flag, "{flag} {between:?}");
        }
    }
}

/// A flag typed wrong is still named as typed: what follows is too short to be a token.
#[test]
fn another_option_that_begins_like_the_token_flag_keeps_its_name() {
    for typed in ["--control-token-fil", "--control-token-path", "--control", "--control-toke", "--", "-"] {
        assert_eq!(option_name(typed), typed);
    }
    assert_eq!(option_name("--control-token-fil=x"), "--control-token-fil");
    assert_eq!(option_name("--control-token-path=C:/a/long/folder/app.token"), "--control-token-path", "its value is not part of the name");
    assert_eq!(option_name("--control_token_path"), "--control_token_path");
    // Long is not a reason to hide a name: the user has to see what was typed wrong.
    for typed in ["--automation-read-rot", "--automation-write-roots", "--a-very-long-option-nobody-knows"] {
        assert_eq!(option_name(typed), typed);
    }
}

/// The flag forgotten: the argument is the token.
#[test]
fn an_argument_that_is_no_option_is_named_only_when_too_short_to_be_a_token() {
    assert_eq!(option_name("serve"), "serve");
    assert_eq!(option_name("serve:now"), "serve");
    for arg in [test_token().as_str(), "sixteen+bytes/ab", "\u{2014}control-token 0123456789"] {
        assert!(option_name(arg) == NOT_SHOWN, "shown, {} bytes long", arg.len());
    }
}
