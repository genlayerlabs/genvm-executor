use super::*;

#[test]
fn a_long_comment_block_before_a_key_parses() {
    let mut input = String::from("outer:\n");
    for i in 0..10_000 {
        input.push_str(&format!("  # line {i}\n"));
    }
    input.push_str("  key: 1\n");

    let expected = serde_json::json!({"outer": {"key": 1}});
    assert_eq!(from_str::<serde_json::Value>(&input).unwrap(), expected);
    assert_eq!(
        from_reader::<serde_json::Value>(input.as_bytes()).unwrap(),
        expected
    );
}

#[test]
fn yaml_1_1_boolean_spellings_stay_strings() {
    let value: serde_json::Value =
        from_str("[yes, no, on, off, y, n, Yes, OFF, true, false]").unwrap();
    assert_eq!(
        value,
        serde_json::json!(["yes", "no", "on", "off", "y", "n", "Yes", "OFF", true, false])
    );
}

#[test]
fn non_core_number_spellings_stay_strings() {
    let value: serde_json::Value =
        from_str("[0123456789, 010, 1_000, 0X1F, 0O17, 0x1f, 0o17, 10, 0, 1.5]").unwrap();
    assert_eq!(
        value,
        serde_json::json!([
            "0123456789",
            "010",
            "1_000",
            "0X1F",
            "0O17",
            31,
            15,
            10,
            0,
            1.5
        ])
    );
}

#[test]
fn merge_keys_expand() {
    let value: serde_json::Value = from_str("a: &a {x: 1, y: 2}\nb: {<<: *a, y: 3}\n").unwrap();
    assert_eq!(
        value,
        serde_json::json!({"a": {"x": 1, "y": 2}, "b": {"x": 1, "y": 3}})
    );
}
