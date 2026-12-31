//! Sheets that are written into workbooks which hold other things besides.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use arrow::array::{ArrayRef, Date32Array, Int64Array, StringArray};
use arrow::record_batch::RecordBatch;
use biggo_plan::{ColType, DataType, Field, Plan, Schema};
use calamine::{Data, Reader as _, Xlsx};
use rust_xlsxwriter::{Chart, Color, Format, Note, Table, Workbook};

use super::*;
use crate::write_excel;

/// A table with a row for each text, its place, and a day.
fn table(texts: &[&str]) -> Arc<Plan> {
    let field = |name, dtype| Field::new(name, ColType::required(dtype));
    let schema = Arc::new(Schema {
        fields: vec![
            field("text", DataType::Str),
            field("n", DataType::Int),
            field("day", DataType::Date),
        ],
    });
    let columns: Vec<ArrayRef> = vec![
        Arc::new(StringArray::from(texts.to_vec())),
        Arc::new(Int64Array::from_iter_values(0..texts.len() as i64)),
        Arc::new(Date32Array::from(vec![20_000; texts.len()])),
    ];
    let names = ["text", "n", "day"].into_iter();
    let rows = RecordBatch::try_from_iter(names.zip(columns)).unwrap();
    Arc::new(crate::memory(schema, vec![rows]))
}

/// A folder for one test, and the file in it that the test writes to.
struct Folder(PathBuf);

impl Folder {
    fn new(name: &str) -> Folder {
        let folder = std::env::temp_dir().join(format!("biggo-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        Folder(folder)
    }

    fn target(&self) -> Target {
        Target::new(self.0.join("book.xlsx"), "book.xlsx")
    }

    fn write(&self, texts: &[&str], sheet: Option<&str>) -> std::result::Result<(), String> {
        write_excel(&table(texts), &self.target(), sheet).map_err(|err| err.message)
    }

    /// The parts of the workbook, by their names.
    fn parts(&self) -> BTreeMap<String, String> {
        let file = File::open(self.target().path).unwrap();
        let mut archive = ZipArchive::new(file).unwrap();
        let mut parts = BTreeMap::new();
        for place in 0..archive.len() {
            let mut part = archive.by_index(place).unwrap();
            let mut bytes = Vec::new();
            part.read_to_end(&mut bytes).unwrap();
            let name = part.name().unwrap().to_string();
            parts.insert(name, String::from_utf8_lossy(&bytes).into_owned());
        }
        parts
    }

    fn put(&self, parts: &[(&str, &str)]) {
        let mut out = ZipWriter::new(File::create(self.target().path).unwrap());
        for (name, text) in parts {
            out.start_file(name, SimpleFileOptions::default()).unwrap();
            out.write_all(text.as_bytes()).unwrap();
        }
        out.finish().unwrap();
    }

    /// The cells of a sheet, row by row.
    fn cells(&self, sheet: &str) -> Vec<Vec<Data>> {
        let file = File::open(self.target().path).unwrap();
        let mut book = Xlsx::new(BufReader::new(file)).unwrap();
        let cells = book.worksheet_range(sheet).unwrap();
        cells.rows().map(<[Data]>::to_vec).collect()
    }

    fn sheets(&self) -> Vec<String> {
        let file = File::open(self.target().path).unwrap();
        Xlsx::new(BufReader::new(file)).unwrap().sheet_names()
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Checks what holds for every workbook: each part is XML, has a type, and is of use, and what
/// a part or a type refers to is there. The parts that nothing refers to are given back.
fn check(parts: &BTreeMap<String, String>) -> Vec<String> {
    let read = |name: &str| Markup::read(parts[name].clone().into_bytes()).unwrap();
    let types = read("[Content_Types].xml");
    let value = |name| {
        let elements = types.inside(types.root());
        let found = elements.filter_map(|element| types.value(element, name));
        found.collect::<Vec<String>>()
    };
    let (kinds, named) = (value("Extension"), value("PartName"));
    for part in &named {
        assert!(parts.contains_key(&part[1..]), "{part} has a type only");
    }
    let mut links = HashMap::new();
    for name in parts.keys().filter(|name| *name != "[Content_Types].xml") {
        read(name);
        let kind = name.rsplit('.').next().unwrap();
        assert!(
            named.iter().any(|part| part[1..] == **name) || kinds.iter().any(|one| one == kind),
            "{name} has no type"
        );
        if let Some(source) = source_of(name) {
            let related = related(&read(name), &source);
            let mut ids: Vec<&String> = related.iter().map(|one| &one.id).collect();
            ids.sort();
            ids.dedup();
            assert_eq!(ids.len(), related.len(), "{name}");
            let targets = related.into_iter().filter_map(|one| one.target);
            let targets: Vec<String> = targets.collect();
            for target in &targets {
                assert!(parts.contains_key(target), "{name} names {target}");
            }
            links.insert(source, targets);
        }
    }
    let used = used(&links);
    let mut unused: Vec<String> = parts.keys().cloned().collect();
    unused.retain(|name| {
        let source = source_of(name);
        !used.contains(name)
            && name != "[Content_Types].xml"
            && !source.is_some_and(|source| source.is_empty() || used.contains(&source))
    });
    unused
}

/// A workbook as somebody makes it, with formulas, colours, charts and notes.
fn full_book(folder: &Folder) {
    let mut book = Workbook::new();
    let mut chart = Chart::new_column();
    chart.add_series().set_values("Data!$B$2:$B$4");
    let data = book.add_worksheet().set_name("Data").unwrap();
    for (row, text) in ["name", "old one", "both", "old two"].iter().enumerate() {
        data.write(row as u32, 0, *text).unwrap();
        data.write(row as u32, 1, row as f64).unwrap();
    }
    data.write_formula(0, 3, "=SUM(B2:B4)").unwrap();
    data.insert_note(1, 1, &Note::new("a remark")).unwrap();
    data.insert_chart(5, 5, &chart).unwrap();
    let sum = book.add_worksheet().set_name("Sum & more").unwrap();
    let red = Format::new().set_background_color(Color::Red).set_bold();
    sum.write_with_format(0, 0, "both", &red).unwrap();
    sum.write_formula(0, 1, "=SUM(Data!B:B)").unwrap();
    sum.write(1, 0, "of the sum").unwrap();
    sum.insert_note(0, 0, &Note::new("stays")).unwrap();
    sum.insert_chart(5, 5, &chart).unwrap();
    sum.set_active(true);
    let mut chart = Chart::new_line();
    chart.add_series().set_values("Data!$B$2:$B$4");
    let charts = book.add_chartsheet().set_name("Chart").unwrap();
    charts.insert_chart(0, 0, &chart).unwrap();
    book.define_name("Names", "=Data!$A$2:$A$4").unwrap();
    book.save(folder.target().path).unwrap();
}

/// The names of the parts that differ between two workbooks.
fn differ(before: &BTreeMap<String, String>, after: &BTreeMap<String, String>) -> Vec<String> {
    let names = before.keys().chain(after.keys());
    let mut names: Vec<String> = names
        .filter(|name| before.get(*name) != after.get(*name))
        .cloned()
        .collect();
    names.sort();
    names.dedup();
    names
}

fn text(value: &str) -> Data {
    Data::String(value.into())
}

#[test]
fn a_sheet_is_added_beside_the_others() {
    let folder = Folder::new("sheet-added");
    full_book(&folder);
    let before = folder.parts();
    assert_eq!(check(&before), [""; 0]);
    folder
        .write(&["new", "a <b> & \"c\"", " d "], Some("New ใหม่"))
        .unwrap();
    let after = folder.parts();
    assert_eq!(check(&after), [""; 0]);
    assert_eq!(
        differ(&before, &after),
        [
            "[Content_Types].xml",
            "xl/_rels/workbook.xml.rels",
            "xl/sharedStrings.xml",
            "xl/styles.xml",
            "xl/workbook.xml",
            "xl/worksheets/sheet3.xml"
        ]
    );
    assert_eq!(folder.sheets(), ["Data", "Sum & more", "Chart", "New ใหม่"]);
    let cells = folder.cells("New ใหม่");
    assert_eq!(cells[0], [text("text"), text("n"), text("day")]);
    let first: Vec<&Data> = cells.iter().map(|row| &row[0]).collect();
    assert_eq!(
        first[1..],
        [&text("new"), &text("a <b> & \"c\""), &text(" d ")]
    );
    assert_eq!(cells[2][1], Data::Float(1.0));
    // A number is a day by the form that its cell has.
    let Data::DateTime(day) = &cells[2][2] else {
        panic!("{:?} is no day", cells[2][2]);
    };
    assert_eq!(day.as_f64(), 45_569.0);
    assert_eq!(folder.cells("Data")[1][0], text("old one"));
    // Two sheets that are chosen at once would both take what somebody types.
    assert!(!after["xl/worksheets/sheet3.xml"].contains("tabSelected"));
}

#[test]
fn a_sheet_is_replaced_with_all_that_is_on_it() {
    let folder = Folder::new("sheet-replaced");
    full_book(&folder);
    let before = folder.parts();
    folder.write(&["new", "both"], Some("data")).unwrap();
    let after = folder.parts();
    assert_eq!(check(&after), [""; 0]);
    assert_eq!(
        differ(&before, &after),
        [
            "[Content_Types].xml",
            "xl/_rels/workbook.xml.rels",
            "xl/charts/chart1.xml",
            "xl/comments1.xml",
            "xl/drawings/_rels/drawing1.xml.rels",
            "xl/drawings/drawing1.xml",
            "xl/drawings/vmlDrawing1.vml",
            "xl/sharedStrings.xml",
            "xl/styles.xml",
            "xl/worksheets/_rels/sheet1.xml.rels",
            "xl/worksheets/sheet1.xml"
        ]
        .into_iter()
        .filter(|name| before.get(*name) != after.get(*name))
        .collect::<Vec<_>>()
    );
    assert!(!after.contains_key("xl/charts/chart1.xml"));
    assert!(!after.contains_key("xl/comments1.xml"));
    assert!(after.contains_key("xl/charts/chart2.xml"));
    assert_eq!(folder.sheets(), ["Data", "Sum & more", "Chart"]);
    let cells = folder.cells("Data");
    assert_eq!((cells.len(), cells[0].len()), (3, 3));
    assert_eq!(cells[1][0], text("new"));
    assert_eq!(folder.cells("Sum & more")[1][0], text("of the sum"));
    // What the old sheet said is not left in the file.
    let texts = &after["xl/sharedStrings.xml"];
    assert!(!texts.contains("old one") && !texts.contains("old two"));
    assert!(after["xl/workbook.xml"].contains("fullCalcOnLoad=\"1\""));

    // Writing it again finds its styles and the places of its texts.
    folder.write(&["new", "both"], Some("Data")).unwrap();
    assert!(differ(&after, &folder.parts()).is_empty());
    // The sheet that is shown first stays that.
    folder.write(&["x"], Some("sum & more")).unwrap();
    let last = folder.parts();
    assert_eq!(check(&last), [""; 0]);
    assert!(last["xl/worksheets/sheet2.xml"].contains("tabSelected=\"1\""));
    assert_eq!(folder.cells("Data"), cells);
}

const MAIN: &str = "http://schemas.openxmlformats.org/spreadsheetml/2006/main";

/// A small workbook whose elements have a prefix, as some programs write them. It has a text
/// that only the sheet `Data` names, and a pivot table that counts its rows.
fn prefixed_book(folder: &Folder, extra: &str) {
    let package = "http://schemas.openxmlformats.org/package/2006";
    let types = format!(
        "\u{feff}<?xml version=\"1.0\"?><c:Types xmlns:c=\"{package}/content-types\">\
         <c:Default Extension=\"rels\" ContentType=\"x\"/>\
         <c:Default Extension=\"XML\" ContentType=\"x\"/>\
         <c:Default Extension=\"xml\" ContentType=\"x\"/></c:Types>"
    );
    let relations = |of: &[(&str, &str)]| {
        let one = |(at, (kind, target)): (usize, &(&str, &str))| {
            format!(
                "<Relationship Id=\"rId{at}\" Type=\"{RELATIONS}/{kind}\" Target=\"{target}\"/>"
            )
        };
        let all: String = of.iter().enumerate().map(one).collect();
        format!("<Relationships xmlns=\"{package}/relationships\">{all}</Relationships>")
    };
    let sheet = |cells: &str| {
        format!(
            "<x:worksheet xmlns:x=\"{MAIN}\"><x:sheetData><x:row r=\"1\">{cells}</x:row>\
             </x:sheetData></x:worksheet>"
        )
    };
    let cell = |at: &str, text: usize| format!("<x:c t='s' r='{at}'><x:v>{text}</x:v></x:c>");
    folder.put(&[
        ("[Content_Types].xml", &types),
        (
            "_rels/.rels",
            &relations(&[("officeDocument", "/book/main.xml")]),
        ),
        (
            "book/main.xml",
            &format!(
                "<x:workbook xmlns:x=\"{MAIN}\"><x:sheets>\
                 <x:sheet xmlns:q=\"{RELATIONS}\" name=\"One\" sheetId=\"4\" q:id=\"rId0\"/>\
                 <x:sheet xmlns:q=\"{RELATIONS}\" name=\"Data\" sheetId=\"9\" q:id=\"rId1\"/>\
                 </x:sheets>{extra}</x:workbook>"
            ),
        ),
        (
            "book/_rels/main.xml.rels",
            &relations(&[
                ("worksheet", "one.xml"),
                ("worksheet", "two.xml"),
                ("sharedStrings", "/book/sharedStrings.xml"),
                ("calcChain", "calc.xml"),
                ("pivotCacheDefinition", "pivot.xml"),
            ]),
        ),
        ("book/one.xml", &sheet(&(cell("A1", 3) + &cell("B1", 1)))),
        (
            "book/two.xml",
            &sheet(&(cell("A1", 0) + &cell("B1", 2) + &cell("C1", 4))),
        ),
        ("book/calc.xml", &format!("<calcChain xmlns=\"{MAIN}\"/>")),
        (
            "book/pivot.xml",
            &format!(
                "<x:pivotCacheDefinition xmlns:x=\"{MAIN}\"><x:cacheSource type=\"worksheet\">\
                 <x:worksheetSource ref=\"A1:C9\" sheet=\"DATA\"/></x:cacheSource>\
                 </x:pivotCacheDefinition>"
            ),
        ),
        (
            "book/sharedStrings.xml",
            &format!(
                "<x:sst xmlns:x=\"{MAIN}\" count=\"5\" uniqueCount=\"5\">\
                 <x:si><x:t>gone 0</x:t></x:si> <x:si><x:t>one</x:t></x:si><x:si/>\
                 <x:si><x:r><x:t>th</x:t></x:r><x:r><x:t>ree</x:t></x:r></x:si>\
                 <x:si><x:t>gone 4</x:t></x:si></x:sst>"
            ),
        ),
    ]);
}

#[test]
fn a_workbook_can_be_written_in_another_way() {
    let folder = Folder::new("sheet-prefix");
    prefixed_book(&folder, "<x:definedNames/><x:oleSize ref=\"A1\"/>");
    assert_eq!(check(&folder.parts()), [""; 0]);
    let before = folder.parts();
    folder.write(&["a", "b < c", "d"], Some("Data")).unwrap();
    let after = folder.parts();
    assert_eq!(check(&after), [""; 0]);
    assert_eq!(folder.sheets(), ["One", "Data"]);
    assert_eq!(folder.cells("One"), [[text("three"), text("one")]]);
    assert_eq!(folder.cells("Data")[2][0], text("b < c"));
    let texts = &after["book/sharedStrings.xml"];
    assert!(!texts.contains("gone"), "{texts}");
    // The new texts take the places of those that are gone.
    assert!(
        texts.contains(
            "<x:si><x:t>text</x:t></x:si><x:si><x:t>one</x:t></x:si><x:si><x:t>n</x:t></x:si>\
             <x:si><x:r><x:t>th</x:t></x:r><x:r><x:t>ree</x:t></x:r></x:si>\
             <x:si><x:t>day</x:t></x:si>"
        ),
        "{texts}"
    );
    assert!(texts.contains("uniqueCount=\"8\"") && !texts.contains(" count="));
    assert!(!after.contains_key("book/calc.xml"));
    assert!(after["book/pivot.xml"].contains("<x:pivotCacheDefinition refreshOnLoad=\"1\""));
    // The formulas are computed anew, which stands where the order of the elements has it.
    let list = &after["book/main.xml"];
    assert!(
        list.contains("<x:definedNames/><x:calcPr fullCalcOnLoad=\"1\"/><x:oleSize"),
        "{list}"
    );
    assert_eq!(before["book/one.xml"], after["book/one.xml"]);

    // A sheet of its own, and no text goes.
    prefixed_book(&folder, "");
    folder.write(&["a"], Some("Three")).unwrap();
    let after = folder.parts();
    assert_eq!(check(&after), [""; 0]);
    assert_eq!(folder.sheets(), ["One", "Data", "Three"]);
    assert_eq!(folder.cells("Data")[0][0], text("gone 0"));
    assert_eq!(folder.cells("Three")[1][0], text("a"));
    assert!(after.contains_key("book/calc.xml"));
    assert_eq!(before["book/pivot.xml"], after["book/pivot.xml"]);
    let list = &after["book/main.xml"];
    assert!(list.contains("sheetId=\"10\""), "{list}");
    assert!(
        list.contains("</x:sheets><x:calcPr fullCalcOnLoad=\"1\"/></x:workbook>"),
        "{list}"
    );
}

#[test]
fn what_would_be_lost_is_not_overwritten() {
    let folder = Folder::new("sheet-refused");
    let refused = |sheet: Option<&str>| {
        let before = std::fs::read(folder.target().path).unwrap();
        let message = folder.write(&["a"], sheet).unwrap_err();
        assert_eq!(before, std::fs::read(folder.target().path).unwrap());
        let message = message.strip_prefix("cannot write book.xlsx: ").unwrap();
        let message = message.strip_prefix("the workbook that is there ");
        let message = message.expect("it is about the workbook").to_string();
        message
            .strip_suffix("; write to another file, or delete this one first")
            .map_or(message.clone(), str::to_string)
    };
    full_book(&folder);
    assert_eq!(
        refused(None),
        "has other sheets: Data, Sum & more, Chart; to write beside them, name the sheet, as in \
         sheet = \"Sheet1\""
    );
    assert_eq!(
        refused(Some("chart")),
        "cannot be changed: its sheet \"chart\" has no cells"
    );
    let mut book = Workbook::new();
    let data = book.add_worksheet().set_name("Data").unwrap();
    data.write(0, 0, "a").unwrap();
    data.add_table(0, 0, 2, 0, &Table::new()).unwrap();
    book.add_worksheet();
    book.save(folder.target().path).unwrap();
    assert_eq!(
        refused(Some("Data")),
        "cannot be changed: its sheet \"Data\" has a table, a pivot table or a query of Excel, \
         which other sheets can depend on"
    );
    // The other sheet has none of that.
    folder.write(&["a"], Some("Sheet2")).unwrap();
    assert_eq!(check(&folder.parts()), [""; 0]);

    prefixed_book(&folder, "");
    let mut parts = folder.parts();
    let list = parts.get_mut("book/main.xml").unwrap();
    *list = list.replace(MAIN, "http://purl.oclc.org/ooxml/spreadsheetml/main");
    let parts: Vec<(&str, &str)> = parts
        .iter()
        .map(|(name, text)| (&**name, &**text))
        .collect();
    folder.put(&parts);
    assert_eq!(
        refused(Some("New")),
        "cannot be changed: it is saved as a \"Strict Open XML Spreadsheet\""
    );
}

#[test]
fn a_workbook_that_changes_meanwhile_is_left_alone() {
    let folder = Folder::new("sheet-raced");
    full_book(&folder);
    let target = folder.target();
    let standing = Standing::open(&target, Some("New"), "Sheet1").unwrap();
    let mut book = std::fs::read(&target.path).unwrap();
    book.extend([0; 10]);
    std::fs::write(&target.path, &book).unwrap();
    let new = File::open(&target.path).unwrap();
    let out = File::create(folder.0.join("out")).unwrap();
    assert_eq!(
        standing
            .unwrap()
            .write(&target, new, out)
            .unwrap_err()
            .message,
        "cannot write book.xlsx: another program changed the workbook that is there while the \
         query ran; run it again"
    );
}

#[test]
fn parts_name_others_by_their_place() {
    assert_eq!(
        resolved("xl", "worksheets/sheet1.xml"),
        "xl/worksheets/sheet1.xml"
    );
    assert_eq!(
        resolved("xl/worksheets", "../media/a.png"),
        "xl/media/a.png"
    );
    assert_eq!(resolved("xl", "/xl/./styles.xml"), "xl/styles.xml");
    assert_eq!(resolved("", "xl\\workbook.xml"), "xl/workbook.xml");
    assert_eq!(resolved("a", "../../../b"), "b");
    for name in ["xl/workbook.xml", "main.xml", "a/b/c.xml"] {
        assert_eq!(source_of(&relations_of(name)).unwrap(), name);
    }
    assert_eq!(relations_of(""), "_rels/.rels");
    assert_eq!(source_of("_rels/.rels").unwrap(), "");
    assert_eq!(source_of("xl/workbook.xml"), None);
    assert_eq!(plain("\\XL\\Styles.xml"), "xl/styles.xml");
}
