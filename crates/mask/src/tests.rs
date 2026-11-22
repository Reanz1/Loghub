use super::*;
use loghub_proto::MaskRuleSpec;

const CASES: &[(&str, &str)] = &[
    ("login password=hunter2 ok", "login password=•••••• ok"),
    ("PASSWD: 's3cr et'", "PASSWD: '••••••'"),
    (
        r#"{"password":"x\"y","user":"bob"}"#,
        r#"{"password":"••••••","user":"bob"}"#,
    ),
    (
        "Authorization: Bearer abc.def.ghi",
        "Authorization: Bearer ••••••",
    ),
    (
        "GET https://bob:pa55@example.com/x",
        "GET https://bob:••••••@example.com/x",
    ),
    ("api_key=AbC123&x=1", "api_key=••••••&x=1"),
    ("AKIAIOSFODNN7EXAMPLE used", "•••••• used"),
    (
        "jwt eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxIn0.sig_value-1",
        "jwt ••••••",
    ),
    ("password policy updated", "password policy updated"),
    ("tokens=5 processed", "tokens=5 processed"),
    ("passwordless login enabled", "passwordless login enabled"),
    // extra edge cases
    ("DB_PASSWORD=hunter2", "DB_PASSWORD=••••••"),
    ("password=hunter2", "password=••••••"),
    ("x token=abc", "x token=••••••"),
    ("password=", "password="),
    (
        "a=1 password=aa&secret=bb",
        "a=1 password=••••••&secret=••••••",
    ),
    (
        "password=a token: 'b' pwd=\"c\"",
        "password=•••••• token: '••••••' pwd=\"••••••\"",
    ),
    ("token: Bearer xyz123", "token: Bearer ••••••"),
    (
        "token=eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxIn0.sig",
        "token=••••••",
    ),
    ("accessToken=x", "accessToken=••••••"),
    ("apiKey: x", "apiKey: ••••••"),
    ("clientSecret=x", "clientSecret=••••••"),
    ("authToken=x", "authToken=••••••"),
    ("db.password=x", "db.password=••••••"),
    ("x-api-key: x", "x-api-key: ••••••"),
    (r#"{"refreshToken":"x"}"#, r#"{"refreshToken":"••••••"}"#),
    ("pass=x ok", "pass=•••••• ok"),
    (r#"{"pass":"x"}"#, r#"{"pass":"••••••"}"#),
    ("pass: the build", "pass: the build"),
    (
        "https://bob:p@ss@example.com/x",
        "https://bob:••••••@example.com/x",
    ),
    (
        r#"{"msg":"{\"password\":\"hunter2\"}"}"#,
        r#"{"msg":"{\"password\":\"••••••\"}"}"#,
    ),
    (r#"password="hunter2"#, r#"password="••••••"#),
    (
        r#"{"password":"hunter2 truncated"#,
        r#"{"password":"••••••"#,
    ),
    ("password='hunter2 x", "password='••••••"),
    (
        "redis://:hunter2@localhost:6379/0",
        "redis://:••••••@localhost:6379/0",
    ),
    ("password=abc;def x", "password=•••••• x"),
    ("password=ab'cd\"e x", "password=•••••• x"),
    ("http://host:8443?to=a@b.com", "http://host:8443?to=a@b.com"),
    ("DB_PASS=x", "DB_PASS=••••••"),
    (r#"{"db_pass":"x"}"#, r#"{"db_pass":"••••••"}"#),
    ("db.pass=x", "db.pass=••••••"),
    ("bypass=1 compass=north", "bypass=1 compass=north"),
    (
        r#"{"msg":"{\"password\":\"hun\\\"ter2\"}"}"#,
        r#"{"msg":"{\"password\":\"••••••\"}"}"#,
    ),
    (
        r#"{"msg":"{\"password\":\"a\\\\\",\"user\":\"bob\"}"}"#,
        r#"{"msg":"{\"password\":\"••••••\",\"user\":\"bob\"}"}"#,
    ),
    (
        r#"{"pwd":12345,"user":"bob"}"#,
        r#"{"pwd":••••••,"user":"bob"}"#,
    ),
    (r#"{"token":null}"#, r#"{"token":••••••}"#),
    (r#"{"token":["a","b"]}"#, r#"{"token":••••••"#),
    (r#"{"password":{"v":"x","w":"y"}}"#, r#"{"password":••••••"#),
    (r#"{"password": ["a", "b"]}"#, r#"{"password": ••••••"#),
    ("password=[a b", "password=••••••"),
    ("", ""),
    ("héllo wörld ✓", "héllo wörld ✓"),
];

#[test]
fn builtin_cases() {
    let m = Masker::builtin();
    for (input, expected) in CASES {
        let mut s = BlockState::default();
        assert_eq!(m.mask(&mut s, input), *expected, "input: {input}");
    }
}

#[test]
fn github_token_masked() {
    let m = Masker::builtin();
    let mut s = BlockState::default();
    let line = format!("token ghp_{}", "a".repeat(36));
    assert_eq!(m.mask(&mut s, &line), "token ••••••");
}

#[test]
fn private_key_block_spans_lines() {
    let m = Masker::builtin();
    let mut s = BlockState::default();
    let b = "-----BEGIN OPENSSH PRIVATE KEY-----";
    let e = "-----END OPENSSH PRIVATE KEY-----";
    assert_eq!(m.mask(&mut s, b), b);
    assert_eq!(m.mask(&mut s, "b3BlbnNzaC1rZXk"), MARKER);
    assert_eq!(m.mask(&mut s, e), e);
    assert_eq!(m.mask(&mut s, "after"), "after");
}

#[test]
fn private_key_single_line_and_tails() {
    let m = Masker::builtin();
    let mut s = BlockState::default();
    let l = "k -----BEGIN PRIVATE KEY-----\\nMIIEabc\\n-----END PRIVATE KEY----- done";
    assert_eq!(
        m.mask(&mut s, l),
        "k -----BEGIN PRIVATE KEY-----••••••-----END PRIVATE KEY----- done"
    );
    assert_eq!(m.mask(&mut s, "next"), "next");
    // header followed by body on same line, END later
    assert_eq!(
        m.mask(&mut s, "-----BEGIN RSA PRIVATE KEY----- MIIE"),
        "-----BEGIN RSA PRIVATE KEY-----••••••"
    );
    assert_eq!(
        m.mask(&mut s, "tailbody-----END RSA PRIVATE KEY-----"),
        "••••••-----END RSA PRIVATE KEY-----"
    );
    assert_eq!(m.mask(&mut s, "after"), "after");
}

#[test]
fn custom_rule_with_secret_group() {
    let m = Masker::with_custom(&[MaskRuleSpec {
        id: "r1".into(),
        pattern: "(?P<secret>sk-[a-z0-9]{8})".into(),
    }])
    .unwrap();
    let mut s = BlockState::default();
    assert_eq!(m.mask(&mut s, "key sk-abcdef12"), "key ••••••");
}

#[test]
fn custom_rule_without_group_masks_whole_match() {
    let m = Masker::with_custom(&[MaskRuleSpec {
        id: "r2".into(),
        pattern: "sk-[a-z0-9]{8}".into(),
    }])
    .unwrap();
    let mut s = BlockState::default();
    assert_eq!(m.mask(&mut s, "key sk-abcdef12 z"), "key •••••• z");
}

#[test]
fn invalid_custom_rule_names_its_id() {
    let err = Masker::with_custom(&[MaskRuleSpec {
        id: "r1".into(),
        pattern: "(".into(),
    }])
    .err()
    .unwrap();
    assert!(matches!(err, MaskError::InvalidPattern { ref id, .. } if id == "r1"));
}

#[test]
fn untouched_line_is_borrowed() {
    let m = Masker::builtin();
    let mut s = BlockState::default();
    assert!(matches!(m.mask(&mut s, "hello"), Cow::Borrowed(_)));
    assert!(matches!(m.mask(&mut s, ""), Cow::Borrowed(_)));
}

#[test]
fn clamp_len_cuts_on_char_boundary() {
    let long = format!("a{}", "é".repeat(20_000));
    let out = clamp_len(&long);
    let suffix = " …[truncated]";
    assert!(out.ends_with(suffix));
    assert_eq!(out.len() - suffix.len(), MAX_LINE_BYTES - 1);
    assert_eq!(&out[..MAX_LINE_BYTES - 1], &long[..MAX_LINE_BYTES - 1]);
    assert!(matches!(clamp_len("short"), Cow::Borrowed("short")));
}

#[test]
fn clamp_len_keeps_a_line_cut_upstream() {
    // A short body that already carries the suffix (cut by the collector).
    let cut = format!("{}{TRUNCATED_SUFFIX}", "a".repeat(MAX_LINE_BYTES - 3));
    assert!(matches!(clamp_len(&cut), Cow::Borrowed(_)));
    let long = "b".repeat(MAX_LINE_BYTES * 2);
    let once = clamp_len(&long).into_owned();
    assert_eq!(clamp_len(&once), once);
    assert_eq!(once.matches(TRUNCATED_SUFFIX).count(), 1);
}

#[test]
fn never_panics_on_long_input() {
    let m = Masker::builtin();
    let mut s = BlockState::default();
    let line = "password=".repeat(5000);
    let _ = m.mask(&mut s, &line);
    let _ = m.mask(&mut s, &"é".repeat(50_000));
}

#[test]
fn unterminated_private_key_closes_after_100_lines() {
    let m = Masker::builtin();
    let mut s = BlockState::default();
    m.mask(&mut s, "-----BEGIN PRIVATE KEY-----");
    for i in 1..=150 {
        let out = m.mask(&mut s, "body");
        if i <= 100 {
            assert_eq!(out, MARKER, "line {i}");
        } else {
            assert_eq!(out, "body", "line {i}");
        }
    }
}

#[test]
fn custom_rule_only_exact_secret_group() {
    let m = Masker::with_custom(&[MaskRuleSpec {
        id: "r3".into(),
        pattern: "key (?P<secret_x>[a-z]+) (?P<secret>[0-9]+)".into(),
    }])
    .unwrap();
    let mut s = BlockState::default();
    assert_eq!(m.mask(&mut s, "key abc 123"), "key abc ••••••");
}

#[test]
fn pgp_private_key_block() {
    let m = Masker::builtin();
    let mut s = BlockState::default();
    let b = "-----BEGIN PGP PRIVATE KEY BLOCK-----";
    let e = "-----END PGP PRIVATE KEY BLOCK-----";
    assert_eq!(m.mask(&mut s, b), b);
    assert_eq!(m.mask(&mut s, "lQOYBF"), MARKER);
    assert_eq!(m.mask(&mut s, e), e);
    assert_eq!(m.mask(&mut s, "after"), "after");
}
