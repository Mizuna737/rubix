use super::*;

#[test]
fn parses_a_bare_key_and_modified_keys() {
    assert_eq!(EmitKey::parse("grave"), Ok(EmitKey { mods: vec![], code: key_code("grave").unwrap() }));
    let k = EmitKey::parse("Control+Shift+x").unwrap();
    assert_eq!(k.mods, vec![LEFT_CTRL, LEFT_SHIFT]);
    assert_eq!(k.code, key_code("x").unwrap());
    assert_eq!(EmitKey::parse("super+ctrl+super+f1").unwrap().mods, vec![LEFT_META, LEFT_CTRL], "duplicate modifiers collapse");
}

#[test]
fn rejects_unknown_missing_and_doubled_keys() {
    assert!(EmitKey::parse("Control+nosuchkey").is_err());
    assert!(EmitKey::parse("Control+Shift").is_err());
    assert!(EmitKey::parse("a+b").is_err());
    assert!(EmitKey::parse("").is_err());
}

#[test]
fn sequence_wraps_the_key_in_its_modifiers() {
    let k = EmitKey::parse("Control+Shift+x").unwrap();
    let x = key_code("x").unwrap();
    assert_eq!(
        k.sequence(|_| false),
        vec![(LEFT_CTRL, true), (LEFT_SHIFT, true), (x, true), (x, false), (LEFT_SHIFT, false), (LEFT_CTRL, false)]
    );
}

#[test]
fn sequence_leaves_held_modifiers_alone() {
    let k = EmitKey::parse("Shift+a").unwrap();
    let a = key_code("a").unwrap();
    assert_eq!(k.sequence(|m| m == LEFT_SHIFT), vec![(a, true), (a, false)]);
}
