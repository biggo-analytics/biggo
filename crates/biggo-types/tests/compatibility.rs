//! New global names can invalidate valid programs. Keep this baseline fixed across 1.x.
use biggo_syntax::TokenKind;

#[test]
fn reserved_names_in_version_one() {
    let expected = include_str!("compat/builtins-1.txt")
        .lines()
        .collect::<Vec<_>>();
    assert_eq!(biggo_types::builtin_names(), expected);
    let mut keywords = TokenKind::KEYWORDS.map(|(name, _)| name);
    keywords.sort_unstable();
    assert_eq!(
        keywords,
        [
            "and", "else", "false", "fn", "if", "import", "in", "let", "match", "not", "null",
            "or", "true", "type",
        ]
    );
}
