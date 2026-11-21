use super::*;

#[test]
fn a_json_object_fills_every_field() {
    let out = parse_line(r#"{"text":"42%","tooltip":"five hour","class":"warning","percentage":42,"alt":"a","extra":1}"#).unwrap();
    assert_eq!(out.text, "42%");
    assert_eq!(out.tooltip.as_deref(), Some("five hour"));
    assert_eq!(out.classes, vec!["warning".to_string()]);
    assert_eq!(out.percentage, Some(42.0));
    assert_eq!(out.alt.as_deref(), Some("a"));
}

#[test]
fn a_plain_line_is_the_text() {
    let out = parse_line("  hello there \r").unwrap();
    assert_eq!(out.text, "hello there");
    assert!(out.classes.is_empty() && out.percentage.is_none() && out.tooltip.is_none());
}

#[test]
fn junk_and_non_objects_fall_back_to_text_and_blanks_are_ignored() {
    assert_eq!(parse_line(r#"{"text": "#).unwrap().text, r#"{"text":"#);
    assert_eq!(parse_line("[1,2]").unwrap().text, "[1,2]");
    assert!(parse_line("   ").is_none());
    assert!(parse_line("").is_none());
}

#[test]
fn missing_fields_default_and_percentage_is_clamped() {
    let out = parse_line(r#"{"percentage":250,"class":["a","b"]}"#).unwrap();
    assert_eq!(out.text, "");
    assert_eq!(out.percentage, Some(100.0));
    assert_eq!(out.classes, vec!["a".to_string(), "b".to_string()]);
    assert_eq!(parse_line("{}").unwrap(), CustomOutput::default());
}
