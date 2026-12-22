//! The wire format and the token's own rules.

use serde_json::json;

use super::super::{ChannelName, MIN_TOKEN_LEN, REFUSED, Token, TokenError, auth_line, check_first_line, constant_time_eq};
use super::test_token;

#[test]
fn the_right_token_is_answered_with_the_request_id() {
    let token = test_token();
    let ok = check_first_line(&auth_line(7, &token), &token).unwrap();
    assert_eq!(ok, json!({"id": 7, "ok": true, "result": {"authenticated": true}}));
}

#[test]
fn a_wrong_missing_or_foreign_first_line_gets_the_same_refusal() {
    let token = test_token();
    let other = test_token();
    let refusal = json!({"ok": false, "error": REFUSED});
    let lines = [
        auth_line(1, &other),
        r#"{"id":1,"method":"auth","params":{"token":""}}"#.to_string(),
        r#"{"id":1,"method":"auth","params":{}}"#.to_string(),
        r#"{"id":1,"method":"auth"}"#.to_string(),
        format!(r#"{{"id":1,"method":"file.save","params":{{"token":"{}"}}}}"#, token.as_str()),
        "POST / HTTP/1.1".to_string(),
        "not json".to_string(),
        String::new(),
    ];
    for line in lines {
        assert_eq!(check_first_line(&line, &token).unwrap_err(), refusal, "{line}");
    }
}

#[test]
fn the_wire_line_is_the_one_sheets_and_slides_speak() {
    let token = Token::parse("0123456789abcdef0123").unwrap();
    assert_eq!(auth_line(0, &token), r#"{"id":0,"method":"auth","params":{"token":"0123456789abcdef0123"}}"#);
}

#[test]
fn a_short_empty_or_multiline_token_is_refused() {
    assert_eq!(Token::parse(&"a".repeat(MIN_TOKEN_LEN - 1)), Err(TokenError::TooShort));
    assert_eq!(Token::parse("   "), Err(TokenError::Empty));
    assert_eq!(Token::parse("0123456789abcdef\n0123"), Err(TokenError::ControlCharacter));
    assert_eq!(Token::parse(&format!("  {}  ", "a".repeat(MIN_TOKEN_LEN))).unwrap().as_str(), "a".repeat(MIN_TOKEN_LEN));
}

#[test]
fn a_generated_token_is_256_random_bits_in_hex_and_never_debug_printed() {
    let (a, b) = (test_token(), test_token());
    assert_eq!(a.as_str().len(), 64);
    assert!(a.as_str().bytes().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));
    assert_ne!(a, b);
    assert!(!format!("{a:?}").contains(a.as_str()));
}

#[test]
fn comparison_is_by_whole_value() {
    assert!(constant_time_eq(b"abc", b"abc"));
    assert!(!constant_time_eq(b"abc", b"abd"));
    assert!(!constant_time_eq(b"abc", b"abcd"));
}

#[test]
fn the_app_name_gives_the_environment_variable() {
    assert_eq!(ChannelName::new("localsheets").unwrap().env_var(), "LOCALSHEETS_CONTROL_TOKEN");
    assert_eq!(ChannelName::new("localplayer2").unwrap().env_var(), "LOCALPLAYER2_CONTROL_TOKEN");
    for bad in ["", "LocalSheets", "local-sheets", "2local", "local/../x", "local sheets"] {
        assert!(ChannelName::new(bad).is_err(), "{bad}");
    }
}

#[test]
fn a_token_with_the_right_start_and_a_wrong_end_is_refused() {
    let token = test_token();
    let mut wrong_end = token.as_str().to_string();
    let last = if wrong_end.ends_with('0') { "1" } else { "0" };
    wrong_end.replace_range(63.., last);
    let line = format!(r#"{{"id":1,"method":"auth","params":{{"token":"{wrong_end}"}}}}"#);
    assert!(check_first_line(&line, &token).is_err());
}

#[test]
fn a_prefix_of_the_token_is_refused() {
    let token = test_token();
    for len in [1, 16, 63] {
        let prefix = &token.as_str()[..len];
        let line = format!(r#"{{"id":1,"method":"auth","params":{{"token":"{prefix}"}}}}"#);
        assert!(check_first_line(&line, &token).is_err(), "prefix of {len}");
    }
}

#[test]
fn the_minimum_is_counted_in_bytes() {
    // "é" is two bytes: eight of them are 16 bytes but 8 characters.
    assert!(Token::parse(&"é".repeat(8)).is_ok());
    assert_eq!(Token::parse(&format!("{}a", "é".repeat(7))), Err(TokenError::TooShort));
}
