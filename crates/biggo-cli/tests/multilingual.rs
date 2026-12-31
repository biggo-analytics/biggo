//! Check scalar, Arrow and file conversions together, including legacy Thai CSV.
use std::path::Path;
use std::process::Command;

fn run(dir: &Path, code: &str, threads: &str) -> String {
    let output = Command::new(env!("CARGO_BIN_EXE_biggo"))
        .current_dir(dir)
        .args(["run", "--threads", threads, "-e", code])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout)
        .unwrap()
        .replace("\r\n", "\n")
}

#[test]
fn scalar_dates_and_numbers_accept_local_spellings() {
    let dir = tempfile::tempdir().unwrap();
    let source = r#"
let วันขาย = parse_date("๒๙ กุมภาพันธ์ ๒๕๖๗", "%d %B %Y", era = "buddhist")
print(วันขาย, format_date(วันขาย, "%OA %-d %OB %Y", era = "buddhist"))
print(parse_datetime("๒๙ ก.พ. ๖๗ ๑๔:๓๐", "%d %b %y %H:%M", era = "buddhist"))
print(try_parse_date("๒๙/๐๒/๒๕๖๘", "%d/%m/%Y", era = "buddhist"))
print(parse_number("฿๑,๒๓๔.๕๐"), to_bool("ใช่"), to_bool("ไม่ใช่"))
print(to_int("१२३"), to_float("١٢.٥"), to_int("９８"), try_to_int("Ⅲ"))
"#;
    assert_eq!(
        run(dir.path(), source, "1"),
        "2024-02-29 วันพฤหัสบดี 29 กุมภาพันธ์ 2567\n2024-02-29T14:30:00\nnull\n1234.5 true false\n123 12.5 98 null\n"
    );
}

#[test]
fn legacy_thai_csv_keeps_text_and_converts_typed_fields() {
    let dir = tempfile::tempdir().unwrap();
    let csv = "ชื่อ,วันที่,จำนวน,ราคา,พร้อม\nกรุงเทพ,๒๙ ก.พ. ๒๕๖๗,๓,฿๑๒.๕,ใช่\nเชียงใหม่,๑ มี.ค. ๒๕๖๗,๔,๒๐ บาท,ไม่ใช่\n";
    let (bytes, _, errors) = encoding_rs::WINDOWS_874.encode(csv);
    assert!(!errors);
    std::fs::write(dir.path().join("sales.csv"), bytes.as_ref()).unwrap();
    let code = r#"
type Sale = { ชื่อ: string, วันที่: date, จำนวน: int, ราคา: decimal, พร้อม: bool }
read_csv<Sale>("sales.csv", encoding = "tis-620", decimal = ".", date_format = "%d %b %Y", era = "buddhist")
  |> select(ชื่อ, วัน = format_date(วันที่, "%Oa %d %Ob %y", era = "buddhist"), จำนวน, ราคา, พร้อม)
  |> write_csv("-")
"#;
    let result = run(dir.path(), code, "1");
    assert_eq!(result, run(dir.path(), code, "4"));
    assert_eq!(
        result,
        "ชื่อ,วัน,จำนวน,ราคา,พร้อม\nกรุงเทพ,พฤ. 29 ก.พ. 67,3,12.5,true\nเชียงใหม่,ศ. 01 มี.ค. 67,4,20,false\n"
    );
}

#[test]
fn conversion_leaves_utf8_and_identifier_text_unchanged() {
    let dir = tempfile::tempdir().unwrap();
    let csv = "label,id,n,date_text\n東京,００１,１２３,２０２６-０３-０７\nالقاهرة,٠٠٢,١٢٣,٢٠٢٦-٠٣-٠٧\nกรุงเทพ,๐๐๓,๑๒๓,๒๐๒๖-๐๓-๐๗\n서울,००४,१२३,२०२६-०३-०७\nSão Paulo,০০৫,১২৩,২০২৬-০৩-০৭\n";
    std::fs::write(dir.path().join("world.csv"), csv).unwrap();
    let code = r#"
type Entry = { label: string, id: string, n: string, date_text: string }
read_csv<Entry>("world.csv")
  |> select(label, id, value = to_int(n), day = parse_date(date_text, "%Y-%m-%d"))
  |> write_csv("-")
"#;
    let result = run(dir.path(), code, "4");
    assert_eq!(
        result,
        "label,id,value,day\n東京,００１,123,2026-03-07\nالقاهرة,٠٠٢,123,2026-03-07\nกรุงเทพ,๐๐๓,123,2026-03-07\n서울,००४,123,2026-03-07\nSão Paulo,০০৫,123,2026-03-07\n"
    );
}
