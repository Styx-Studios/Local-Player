//! `--control-token VALUE`.

use super::super::take_token_flag;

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
