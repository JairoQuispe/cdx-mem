use std::io;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let texts: Vec<String> = serde_json::from_reader(io::stdin().lock())?;
    let encoding = tiktoken::get_encoding("o200k_base").expect("bundled o200k_base");
    let counts: Vec<_> = texts.iter().map(|text| encoding.count(text)).collect();
    println!("{}", serde_json::to_string(&counts)?);
    Ok(())
}

#[test]
fn counts_match_the_bundled_o200k_vocabulary() {
    let encoding = tiktoken::get_encoding("o200k_base").unwrap();
    assert_eq!(
        [
            "",
            "hello world",
            "Decisión del proyecto: memoria local.",
            "🦀\n日本語",
        ]
        .map(|text| encoding.count(text)),
        [0, 2, 8, 6]
    );
}
