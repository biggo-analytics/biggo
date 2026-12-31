//! Exercise lexing, parsing, recovery, checking and diagnostic rendering together.
//! These inputs are never executed. A fixed seed makes each failure reproducible.
use biggo_eval::Session;

#[test]
fn check_mutated_programs() {
    let mut seed = 37u64;
    let mut choice = |n: usize| {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
        (seed >> 32) as usize % n
    };
    let samples = [
        "fn twice(x: int) { x * 2 }\nprint(twice(3))",
        "let s = from_rows([{k: 1, n: 3}])\ns |> group(k) |> agg(t = sum(n)) |> print()",
        "let xs = [1, 2, 3]\nprint(map(xs, fn(x) { x + 1 }))",
        "type R = { n: int? }\nprint(read_csv<R>(\"a.csv\") |> where(n > 1))",
    ];
    let insertions = [
        "",
        "→",
        "ไทย",
        "\0",
        "\n",
        "\"",
        "\\",
        "{",
        ")",
        "=",
        "??",
        " |> ",
        "1e99",
        "𝟙",
        "null",
        "fn",
    ];
    let mut rejected = 0;
    for _ in 0..1000 {
        let mut source = samples[choice(samples.len())].to_owned();
        for _ in 0..=choice(6) {
            let offsets: Vec<_> = source
                .char_indices()
                .map(|(at, _)| at)
                .chain([source.len()])
                .collect();
            let start = choice(offsets.len());
            let end = (start + choice(4)).min(offsets.len() - 1);
            source.replace_range(
                offsets[start]..offsets[end],
                insertions[choice(insertions.len())],
            );
        }
        let mut session = Session::new(std::io::sink());
        if let Err(errors) = session.check("mutated.bgo", &source) {
            assert!(!errors.render().is_empty());
            rejected += 1;
        }
    }
    assert!(rejected > 500 && rejected < 1000, "{rejected}");
}
