//! A workbook that is there already, into which one sheet is written. A workbook is a zip of
//! parts that name each other. All but the few that list the sheets, the texts and the styles
//! are taken over byte by byte, so that the other sheets keep their formulas, charts and colours.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs::{File, Metadata};
use std::io::{self, BufRead, BufReader, BufWriter, Read, Write};
use std::ops::Range;

use biggo_plan::Quoted;
use quick_xml::Reader;
use quick_xml::escape::escape;
use quick_xml::events::Event;
use zip::read::ZipFile;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, DateTime, ZipArchive, ZipWriter};

use crate::Result;
use crate::draft::Target;
use crate::mapped::written_between;
use crate::markup::{Element, Markup, Unreadable};

type Kept<T> = std::result::Result<T, Unreadable>;

const RELATIONS: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
const CONTENT: &str = "application/vnd.openxmlformats-officedocument.spreadsheetml";
const TYPES: &str = "[content_types].xml";

/// The largest part that is read into memory as a whole. None of those comes near it, unless
/// the file is damaged, or made to fill the memory.
const LARGEST: u64 = 1 << 30;

/// What a sheet can have around its cells that is gone with them. Anything else, such as a table
/// or a pivot table, other sheets may depend on.
const ITS_OWN: [&str; 11] = [
    "comments",
    "control",
    "ctrlProp",
    "customProperty",
    "drawing",
    "hyperlink",
    "image",
    "oleObject",
    "package",
    "printerSettings",
    "threadedComment",
];

/// The name of a part in the form in which names are compared: those that differ only in the
/// case of their letters are one.
fn plain(name: &str) -> String {
    let name = name.replace('\\', "/").to_ascii_lowercase();
    name.trim_start_matches('/').to_string()
}

/// The parts of a workbook.
struct Parts {
    archive: ZipArchive<BufReader<File>>,
    /// The place of each, by its plain name.
    places: HashMap<String, usize>,
}

impl Parts {
    fn open(file: File) -> Kept<Parts> {
        let archive = ZipArchive::new(BufReader::new(file)).map_err(|err| err.to_string())?;
        let mut places = HashMap::new();
        for (place, name) in archive.file_names().enumerate() {
            let name = name.map_err(|err| err.to_string())?;
            if places.insert(plain(&name), place).is_some() {
                return Err(format!("it has two parts named {name}"));
            }
        }
        Ok(Parts { archive, places })
    }

    fn has(&self, name: &str) -> bool {
        self.places.contains_key(&plain(name))
    }

    fn part(&mut self, name: &str) -> Kept<ZipFile<'_, BufReader<File>>> {
        let missing = || format!("it has no part {name}");
        let place = *self.places.get(&plain(name)).ok_or_else(missing)?;
        let part = self.archive.by_index(place);
        part.map_err(|err| format!("its part {name} cannot be read: {err}"))
    }

    fn read(&mut self, name: &str) -> Kept<Vec<u8>> {
        let mut bytes = Vec::new();
        let mut part = self.part(name)?.take(LARGEST + 1);
        let read = part.read_to_end(&mut bytes);
        read.map_err(|err| format!("its part {name} cannot be read: {err}"))?;
        match bytes.len() as u64 > LARGEST {
            true => Err(format!("its part {name} is too large")),
            false => Ok(bytes),
        }
    }

    fn markup(&mut self, name: &str) -> Kept<Markup> {
        let read = Markup::read(self.read(name)?);
        read.map_err(|why| format!("its part {name} cannot be read: {why}"))
    }

    /// The parts that each part refers to, by plain names. The workbook as a whole has no name.
    fn links(&mut self) -> Kept<HashMap<String, Vec<String>>> {
        let names: Vec<String> = self.places.keys().cloned().collect();
        let mut links = HashMap::new();
        for name in names {
            if let Some(source) = source_of(&name) {
                let related = related(&self.markup(&name)?, &source);
                let targets = related.into_iter().filter_map(|relation| relation.target);
                links.insert(source, targets.map(|target| plain(&target)).collect());
            }
        }
        Ok(links)
    }
}

/// The name of the part that says what another one refers to.
fn relations_of(name: &str) -> String {
    match name.rsplit_once('/') {
        Some((folder, file)) => format!("{folder}/_rels/{file}.rels"),
        None => format!("_rels/{name}.rels"),
    }
}

/// The part whose references are in the part `name`, if that is what it holds.
fn source_of(name: &str) -> Option<String> {
    let (folder, file) = name.rsplit_once('/')?;
    let file = file.strip_suffix(".rels")?;
    if folder == "_rels" {
        return Some(file.to_string());
    }
    let folder = folder.strip_suffix("/_rels")?;
    Some(format!("{folder}/{file}"))
}

/// What a part refers to.
struct Relation {
    id: String,
    /// What the other is to it, such as `worksheet`.
    kind: String,
    /// The name of the other, if it is in the workbook.
    target: Option<String>,
    element: Element,
}

fn related(markup: &Markup, source: &str) -> Vec<Relation> {
    let folder = source.rsplit_once('/').map_or("", |(folder, _)| folder);
    let elements = markup.inside(markup.root());
    let relation = |element: &Element| {
        let value = |name| markup.value(element, name).unwrap_or_default();
        let outside = value("TargetMode") == "External";
        let kind = value("Type");
        Relation {
            id: value("Id"),
            kind: kind.rsplit('/').next().unwrap_or("").to_string(),
            target: (!outside).then(|| resolved(folder, &value("Target"))),
            element: element.clone(),
        }
    };
    elements.map(relation).collect()
}

/// The name of the part that a part in `folder` calls `target`.
fn resolved(folder: &str, target: &str) -> String {
    let target = target.replace('\\', "/");
    let mut steps: Vec<&str> = match target.starts_with('/') {
        true => Vec::new(),
        false => folder.split('/').collect(),
    };
    for step in target.split('/') {
        match step {
            "." => {}
            ".." => drop(steps.pop()),
            step => steps.push(step),
        }
    }
    steps.retain(|step| !step.is_empty());
    steps.join("/")
}

/// All parts that a workbook uses, from what each of them refers to.
fn used(links: &HashMap<String, Vec<String>>) -> HashSet<String> {
    let mut used = HashSet::new();
    let mut next = VecDeque::from([String::new()]);
    while let Some(name) = next.pop_front() {
        for target in links.get(&name).into_iter().flatten() {
            if used.insert(target.clone()) {
                next.push_back(target.clone());
            }
        }
    }
    used
}

/// A sheet that a workbook lists.
struct Listed {
    name: String,
    /// Which of the relations of the workbook leads to it, as a rule.
    relation: Option<usize>,
}

/// A workbook that keeps its other sheets when one is written into it.
pub(crate) struct Standing {
    parts: Parts,
    /// What the system said of the file when it was opened.
    before: Metadata,
    /// The name of the part that lists the sheets, and what is in it.
    name: String,
    workbook: Markup,
    /// The parts that it refers to, as they are written and read.
    relations: Markup,
    related: Vec<Relation>,
    sheets: Vec<Listed>,
    /// The name of the sheet to write, and which of the sheets it takes the place of.
    sheet: String,
    replaced: Option<usize>,
}

/// What to do about a file that cannot be written into.
const WAY_OUT: &str = "write to another file, or delete this one first";

impl Standing {
    /// The workbook at `target`, if it has other sheets than the one that is written, which is
    /// called `usual` if the program does not name it. Without others it is replaced whole.
    pub(crate) fn open(
        target: &Target,
        sheet: Option<&str>,
        usual: &str,
    ) -> Result<Option<Standing>> {
        let refuse = |why: String| Err(target.refuse(why));
        let existing = std::fs::metadata(&target.path).ok();
        // What is no file, such as a pipe, has no sheets, and may have any name.
        if existing.as_ref().is_some_and(|found| !found.is_file()) {
            return Ok(None);
        }
        let extension = target.path.extension().and_then(|name| name.to_str());
        if !extension.is_some_and(|name| name.eq_ignore_ascii_case("xlsx")) {
            return refuse("the name of a workbook has to end in .xlsx".into());
        }
        let Some(before) = existing.filter(|found| found.len() > 0) else {
            return Ok(None);
        };
        let file = crate::open(&target.path, &target.shown)?;
        let standing = match Standing::read(file, before, sheet.unwrap_or(usual)) {
            Ok(standing) => standing,
            Err(why) => {
                return refuse(format!(
                    "the file that is there cannot be read as a workbook ({why}); {WAY_OUT}"
                ));
            }
        };
        let mut others: Vec<&str> = standing.sheets.iter().map(|one| &*one.name).collect();
        if let Some(replaced) = standing.replaced {
            others.remove(replaced);
        }
        if others.is_empty() {
            return Ok(None);
        }
        if sheet.is_none() {
            return refuse(format!(
                "the workbook that is there has other sheets: {}; to write beside them, name the \
                 sheet, as in sheet = {}",
                others.join(", "),
                Quoted(usual)
            ));
        }
        Ok(Some(standing))
    }

    fn read(file: File, before: Metadata, sheet: &str) -> Kept<Standing> {
        let mut parts = Parts::open(file)?;
        let outermost = related(&parts.markup(&relations_of(""))?, "");
        let mut found = outermost.into_iter();
        let name = found.find(|relation| relation.kind == "officeDocument");
        let name = name.and_then(|relation| relation.target);
        let name = name.ok_or("there is no workbook in it")?;
        let workbook = parts.markup(&name)?;
        let relations = parts.markup(&relations_of(&name))?;
        let related = related(&relations, &name);
        let list = workbook.section("sheets");
        let list = list.ok_or("it does not list its sheets")?;
        let sheets: Vec<Listed> = workbook
            .inside(list)
            .map(|listed| {
                let id = workbook.prefixed_value(listed, "id");
                Listed {
                    name: workbook.value(listed, "name").unwrap_or_default(),
                    relation: related.iter().position(|one| Some(&one.id) == id.as_ref()),
                }
            })
            .collect();
        // Excel takes two names that differ only in the case of their letters for one.
        let same = |one: &Listed| one.name.to_lowercase() == sheet.to_lowercase();
        Ok(Standing {
            replaced: sheets.iter().position(same),
            sheet: sheet.to_string(),
            parts,
            before,
            name,
            workbook,
            relations,
            related,
            sheets,
        })
    }

    /// The part that holds a sheet, if that is a sheet of cells.
    fn cells_of(&self, sheet: &Listed) -> Option<&str> {
        let relation = &self.related[sheet.relation?];
        let of_cells = relation.kind == "worksheet";
        relation.target.as_deref().filter(|_| of_cells)
    }

    /// The first part that the workbook refers to as one of that kind.
    fn part_of_kind(&self, kind: &str) -> Option<String> {
        let mut related = self.related.iter();
        let found = related.find(|relation| relation.kind == kind);
        found.and_then(|relation| relation.target.clone())
    }

    /// Checks that the sheet can be written into the workbook, before the query runs.
    pub(crate) fn check(&mut self, target: &Target) -> Result<()> {
        let refused = |why: String| {
            target.refuse(format!(
                "the workbook that is there cannot be changed: {why}; {WAY_OUT}"
            ))
        };
        self.fits().map_err(refused)
    }

    fn fits(&mut self) -> Kept<()> {
        let root = self.workbook.root();
        let namespace = match root.prefix.strip_suffix(':') {
            Some(prefix) => self.workbook.value(root, &format!("xmlns:{prefix}")),
            None => self.workbook.value(root, "xmlns"),
        };
        if namespace.is_some_and(|namespace| namespace.contains("purl.oclc.org")) {
            return Err("it is saved as a \"Strict Open XML Spreadsheet\"".into());
        }
        let cells = self.sheets.iter().filter_map(|sheet| self.cells_of(sheet));
        let mut needed: Vec<String> = cells.map(str::to_string).collect();
        needed.extend(self.part_of_kind("sharedStrings"));
        needed.push(TYPES.to_string());
        if let Some(part) = needed.into_iter().find(|part| !self.parts.has(part)) {
            return Err(format!("it has no part {part}"));
        }
        if let Some(styles) = self.part_of_kind("styles") {
            Styles::read(self.parts.markup(&styles)?)?;
        }
        if let Some(replaced) = self.replaced {
            let sheet = Quoted(&self.sheet).to_string();
            let part = self.cells_of(&self.sheets[replaced]);
            let part = part.ok_or_else(|| format!("its sheet {sheet} has no cells"))?;
            let part = part.to_string();
            let relations = relations_of(&part);
            if self.parts.has(&relations) {
                let related = related(&self.parts.markup(&relations)?, &part);
                let own = |relation: &Relation| {
                    let kind = relation.kind.as_str();
                    ITS_OWN.contains(&kind) || kind.to_lowercase().ends_with("drawing")
                };
                if !related.iter().all(own) {
                    return Err(format!(
                        "its sheet {sheet} has a table, a pivot table or a query of Excel, which \
                         other sheets can depend on"
                    ));
                }
            }
        }
        Ok(())
    }

    /// Writes the workbook to `out` with the sheet of the workbook `new`, which has no other.
    pub(crate) fn write(self, target: &Target, new: File, out: File) -> Result<()> {
        let now = std::fs::metadata(&target.path);
        if now.map_or(true, |now| written_between(&self.before, &now)) {
            return Err(target.refuse(
                "another program changed the workbook that is there while the query ran; run it \
                 again",
            ));
        }
        self.write_with(new, out).map_err(|why| target.refuse(why))
    }

    fn write_with(mut self, new: File, out: File) -> Kept<()> {
        let mut new = Parts::open(new)?;
        let sheet = new.part_of_new("worksheet")?;
        // The parts that are written anew, by their plain names, and those that are new.
        let mut changed: HashMap<String, Vec<u8>> = HashMap::new();
        let mut added: Vec<(String, Vec<u8>)> = Vec::new();
        let mut types = self.parts.markup(TYPES)?;
        let folder = self.name.rsplit_once('/').map_or("", |(folder, _)| folder);
        let folder = folder.to_string();

        let new_styles = new.part_of_new("styles")?;
        let styles = match self.part_of_kind("styles") {
            Some(part) => {
                let mut styles = Styles::read(self.parts.markup(&part)?)?;
                let looks = looks(&new.markup(&new_styles)?)?;
                let numbers = looks.iter().map(|look| styles.number(look)).collect();
                changed.insert(plain(&part), styles.changed().into_bytes());
                numbers
            }
            // The new workbook brings its own.
            None => {
                let text = new.read(&new_styles)?;
                let part = self.add(&mut types, &folder, "styles", "styles");
                added.push((part, text));
                Vec::new()
            }
        };

        let new_texts = new.part_of_new("sharedStrings")?;
        let new_texts = Texts::read(new.read(&new_texts)?)?;
        let texts = match self.part_of_kind("sharedStrings") {
            Some(part) => {
                let old = Texts::read(self.parts.read(&part)?)?;
                let used = self.used_texts(old.entries.len())?;
                let (table, numbers) = old.with(&new_texts, &used);
                changed.insert(plain(&part), table.into_bytes());
                numbers
            }
            None => {
                let part = self.add(&mut types, &folder, "sharedStrings", "sharedStrings");
                added.push((part, new_texts.text.into_bytes()));
                (0..new_texts.entries.len()).collect()
            }
        };

        let gone = self.gone(&mut types)?;
        let active = self.active();
        let place = match self.replaced {
            Some(replaced) => {
                self.refresh_pivots(&mut changed)?;
                let part = self.cells_of(&self.sheets[replaced]);
                Place {
                    replaced: part.map(plain),
                    part: String::new(),
                    selected: replaced == active,
                }
            }
            None => Place {
                replaced: None,
                part: self.add_sheet(&mut types, &folder),
                selected: false,
            },
        };
        self.recalculate();
        changed.insert(plain(TYPES), types.changed().into_bytes());
        let relations = plain(&relations_of(&self.name));
        changed.insert(relations, self.relations.changed().into_bytes());
        changed.insert(plain(&self.name), self.workbook.changed().into_bytes());

        let failed = |err: zip::result::ZipError| err.to_string();
        let mut out = ZipWriter::new(BufWriter::new(out));
        let options = SimpleFileOptions::default()
            .compression_method(CompressionMethod::Deflated)
            .last_modified_time(DateTime::default());
        // A part of 4 GB and more has to be announced.
        let size = new.part(&sheet)?.size();
        let of_sheet = options.large_file(size > u64::from(u32::MAX) / 4 * 3);
        let mut write_sheet = |out: &mut ZipWriter<BufWriter<File>>, name: &str| -> Kept<()> {
            out.start_file(name, of_sheet).map_err(failed)?;
            // Packing a few bytes at a time would take most of the time.
            let mut out = BufWriter::with_capacity(1 << 18, out);
            let part = new.part(&sheet)?;
            let copied = copy_sheet(part, &mut out, &styles, &texts, place.selected);
            let copied = copied.and_then(|()| out.flush());
            copied.map_err(|err| err.to_string())
        };
        for index in 0..self.parts.archive.len() {
            let part = self.parts.archive.by_index_raw(index).map_err(failed)?;
            let name = part.name().map_err(failed)?.to_string();
            let known = plain(&name);
            if gone.contains(&known) {
                continue;
            }
            if place.replaced.as_ref() == Some(&known) {
                write_sheet(&mut out, &name)?;
            } else if let Some(text) = changed.get(&known) {
                out.start_file(name, options).map_err(failed)?;
                out.write_all(text).map_err(|err| err.to_string())?;
            } else {
                out.raw_copy_file(part).map_err(failed)?;
            }
        }
        if place.replaced.is_none() {
            write_sheet(&mut out, &place.part)?;
        }
        for (name, text) in added {
            out.start_file(name, options).map_err(failed)?;
            out.write_all(&text).map_err(|err| err.to_string())?;
        }
        let mut out = out.finish().map_err(failed)?;
        out.flush().map_err(|err| err.to_string())
    }

    /// Adds a part that the workbook refers to, and gives it a name, which begins with `name`.
    fn add(&mut self, types: &mut Markup, folder: &str, name: &str, kind: &str) -> String {
        let path = |number: Option<usize>| {
            let number = number.map(|number| number.to_string()).unwrap_or_default();
            resolved(folder, &format!("{name}{number}.xml"))
        };
        // A sheet has a number even if it is the only one.
        let first = (kind != "worksheet").then_some(None);
        let mut paths = first.into_iter().chain((1..).map(Some)).map(path);
        let taken = |path: &String| self.parts.has(path);
        let path = paths.find(|path| !taken(path)).expect("a name is free");
        let mut ids = (1..).map(|number| format!("rId{number}"));
        let known = |id: &String| self.related.iter().any(|relation| relation.id == *id);
        let id = ids.find(|id| !known(id)).expect("an id is free");

        let root = self.relations.root().clone();
        let relation = format!(
            "<{}Relationship Id=\"{id}\" Type=\"{RELATIONS}/{kind}\" Target=\"/{path}\"/>",
            root.prefix
        );
        self.relations.add_inside(&root, relation);
        self.related.push(Relation {
            id,
            kind: kind.to_string(),
            target: Some(path.clone()),
            element: root,
        });
        let root = types.root().clone();
        let content = format!(
            "<{}Override PartName=\"/{path}\" ContentType=\"{CONTENT}.{kind}+xml\"/>",
            root.prefix
        );
        types.add_inside(&root, content);
        path
    }

    /// Lists the new sheet after the others, and gives the name of its part.
    fn add_sheet(&mut self, types: &mut Markup, folder: &str) -> String {
        let part = self.add(types, folder, "worksheets/sheet", "worksheet");
        let id = self.related.last().map(|relation| relation.id.clone());
        let list = self.workbook.section("sheets").cloned();
        let list = list.expect("the workbook lists its sheets");
        let listed = self.workbook.inside(&list);
        let numbers = listed.filter_map(|one| self.workbook.value(one, "sheetId"));
        let last = numbers
            .filter_map(|number| number.parse::<u32>().ok())
            .max();
        // The prefix that the workbook has for what refers to other parts, or one for here.
        let root = self.workbook.pairs(self.workbook.root()).into_iter();
        let mut prefixes = root.filter_map(|(name, value)| {
            let prefix = name.strip_prefix("xmlns:")?.to_string();
            (value == RELATIONS).then_some(prefix)
        });
        let (prefix, declared) = match prefixes.next() {
            Some(prefix) => (prefix, String::new()),
            None => ("r".to_string(), format!(" xmlns:r=\"{RELATIONS}\"")),
        };
        let sheet = format!(
            "<{}sheet{declared} name=\"{}\" sheetId=\"{}\" {prefix}:id=\"{}\"/>",
            list.prefix,
            escape(&*self.sheet),
            last.unwrap_or(0) + 1,
            id.unwrap_or_default()
        );
        self.workbook.add_inside(&list, sheet);
        part
    }

    /// The place of the sheet that Excel shows first.
    fn active(&self) -> usize {
        let views = self.workbook.section("bookViews");
        let first = views.and_then(|views| self.workbook.inside(views).next());
        let active = first.and_then(|view| self.workbook.value(view, "activeTab"));
        active.and_then(|tab| tab.parse().ok()).unwrap_or(0)
    }

    /// Has Excel compute the formulas anew when it opens the workbook: their results that are
    /// kept in the file are those of the old sheet.
    fn recalculate(&mut self) {
        let anew = "fullCalcOnLoad";
        if let Some(settings) = self.workbook.section("calcPr").cloned() {
            return self.workbook.set(&settings, anew, "1");
        }
        // The sections of a workbook have an order.
        let before = [
            "definedNames",
            "externalReferences",
            "functionGroups",
            "sheets",
        ];
        let mut before = before.iter().filter_map(|name| self.workbook.section(name));
        if let Some(before) = before.next().cloned() {
            let settings = format!("<{}calcPr {anew}=\"1\"/>", before.prefix);
            self.workbook.add_after(&before, settings);
        }
    }

    /// The parts that are of no use any more when a sheet is replaced, by their plain names: its
    /// drawings and comments, and the order in which its formulas were computed.
    fn gone(&mut self, types: &mut Markup) -> Kept<HashSet<String>> {
        let Some(replaced) = self.replaced else {
            return Ok(HashSet::new());
        };
        let sheet = self.cells_of(&self.sheets[replaced]).map(plain);
        let sheet = sheet.unwrap_or_default();
        let mut links = self.parts.links()?;
        let before = used(&links);
        links.remove(&sheet);
        let order = self.part_of_kind("calcChain").map(|part| plain(&part));
        if let Some(order) = order {
            for targets in links.values_mut() {
                targets.retain(|target| *target != order);
            }
            let mut related = self.related.iter();
            let relation = related.find(|relation| relation.kind == "calcChain");
            let element = relation.map(|relation| relation.element.clone());
            element.iter().for_each(|one| self.relations.remove(one));
        }
        let after = used(&links);
        let mut gone: HashSet<String> = before.difference(&after).cloned().collect();
        let root = types.root().clone();
        let listed: Vec<Element> = types.inside(&root).cloned().collect();
        for element in listed {
            let part = types.value(&element, "PartName");
            if part.is_some_and(|part| gone.contains(&plain(&part))) {
                types.remove(&element);
            }
        }
        let relations: Vec<String> = gone.iter().map(|part| relations_of(part)).collect();
        gone.extend(relations);
        gone.insert(relations_of(&sheet));
        Ok(gone)
    }

    /// Which of the texts of the workbook its other sheets need. Those of a sheet that is
    /// replaced have to go, or they would be found in the file for ever.
    fn used_texts(&mut self, count: usize) -> Kept<Vec<bool>> {
        let Some(replaced) = self.replaced else {
            return Ok(vec![true; count]);
        };
        let mut others = Vec::new();
        for (place, sheet) in self.sheets.iter().enumerate() {
            if place == replaced {
                continue;
            }
            match self.cells_of(sheet) {
                Some(part) => others.push(part.to_string()),
                // A sheet with a chart alone names no text. What is neither may do so.
                None => match sheet.relation.map(|at| self.related[at].kind.as_str()) {
                    Some("chartsheet") => {}
                    _ => return Ok(vec![true; count]),
                },
            }
        }
        let mut used = vec![false; count];
        for part in others {
            mark_texts(self.parts.part(&part)?, &mut used)
                .map_err(|why| format!("its part {part} cannot be read: {why}"))?;
        }
        Ok(used)
    }

    /// Has Excel fill the pivot tables that count the rows of the replaced sheet anew.
    fn refresh_pivots(&mut self, changed: &mut HashMap<String, Vec<u8>>) -> Kept<()> {
        let of_pivots = |relation: &&Relation| relation.kind == "pivotCacheDefinition";
        let caches = self.related.iter().filter(of_pivots);
        let caches: Vec<String> = caches.filter_map(|one| one.target.clone()).collect();
        for part in caches {
            let mut cache = self.parts.markup(&part)?;
            let root = cache.root().clone();
            let source = cache.section("cacheSource").cloned();
            let source = source.and_then(|source| cache.inside(&source).next().cloned());
            let Some(source) = source.filter(|source| source.name == "worksheetSource") else {
                continue;
            };
            // One that names no sheet has a name for its cells, which can be anywhere.
            let sheet = cache.value(&source, "sheet");
            if sheet.is_none_or(|sheet| sheet.to_lowercase() == self.sheet.to_lowercase()) {
                cache.set(&root, "refreshOnLoad", "1");
                changed.insert(plain(&part), cache.changed().into_bytes());
            }
        }
        Ok(())
    }
}

/// Where the new sheet goes.
struct Place {
    /// The plain name of the part that it takes the place of.
    replaced: Option<String>,
    /// The name of its part if it is a new one.
    part: String,
    /// Whether it is the sheet that Excel shows first.
    selected: bool,
}

impl Parts {
    /// The part of that kind in a workbook that was just written.
    fn part_of_new(&mut self, kind: &str) -> Kept<String> {
        let name = "xl/workbook.xml";
        let related = related(&self.markup(&relations_of(name))?, name);
        let mut found = related.into_iter().filter(|relation| relation.kind == kind);
        let target = found.next().and_then(|relation| relation.target);
        target.ok_or_else(|| format!("the new sheet has no part {kind}"))
    }
}

/// How the cells of the new sheet look that do not look as usual.
struct Look {
    /// The form of its numbers, as Excel writes forms.
    form: Option<String>,
    bold: bool,
}

/// The number and the text of each form of numbers that is not built into Excel.
fn forms(styles: &Markup) -> Vec<(u32, String)> {
    let Some(list) = styles.section("numFmts") else {
        return Vec::new();
    };
    let form = |one| {
        let number = styles.value(one, "numFmtId")?.parse().ok()?;
        Some((number, styles.value(one, "formatCode")?))
    };
    styles.inside(list).filter_map(form).collect()
}

/// The looks of a workbook that was just written, by the numbers that its cells give them.
fn looks(styles: &Markup) -> Kept<Vec<Look>> {
    let forms = forms(styles);
    let list = styles.section("cellXfs");
    let list = list.ok_or("the new sheet has no styles")?;
    let look = |one| {
        let number = |name| {
            let value = styles.value(one, name)?;
            value.parse::<u32>().ok()
        };
        let form = forms
            .iter()
            .find(|(form, _)| number("numFmtId") == Some(*form));
        Look {
            form: form.map(|(_, text)| text.clone()),
            bold: number("fontId").is_some_and(|font| font > 0),
        }
    };
    Ok(styles.inside(list).map(look).collect())
}

/// The styles of a workbook, to which those of the new sheet are added.
struct Styles {
    markup: Markup,
    /// The lists of the fonts and of the looks of cells.
    fonts: Element,
    cells: Element,
    forms: Vec<(u32, String)>,
    /// What is inside each font, and the attributes of each look that has nothing else.
    font_texts: Vec<String>,
    looks: Vec<Option<Vec<(String, String)>>>,
    /// The font of the workbook, in bold.
    bold: String,
    /// How many there were of each before.
    known: (usize, usize, usize),
}

impl Styles {
    fn read(markup: Markup) -> Kept<Styles> {
        let section = |name: &str| {
            let found = markup.section(name).cloned();
            found.ok_or_else(|| format!("its styles have no `{name}`"))
        };
        let (fonts, cells) = (section("fonts")?, section("cellXfs")?);
        let forms = forms(&markup);
        let first = markup.inside(&fonts).next();
        let is_bold = |first| {
            let mut inside = markup.inside(first);
            inside.any(|one| one.name == "b" && markup.value(one, "val").is_none())
        };
        let usual = first.map_or("", |first| markup.inner_text(first));
        let bold = match first.is_some_and(is_bold) {
            true => usual.to_string(),
            false => format!("<{}b/>{usual}", fonts.prefix),
        };
        let font_texts = markup.inside(&fonts);
        let font_texts = font_texts.map(|font| markup.inner_text(font).to_string());
        let font_texts: Vec<String> = font_texts.collect();
        let looks = markup.inside(&cells).map(|look| {
            let alone = markup.inner_text(look).trim().is_empty();
            alone.then(|| sorted(markup.pairs(look)))
        });
        let looks: Vec<_> = looks.collect();
        Ok(Styles {
            known: (forms.len(), font_texts.len(), looks.len()),
            markup,
            fonts,
            cells,
            forms,
            font_texts,
            looks,
            bold,
        })
    }

    /// The number of a look, which is added if the workbook does not have it yet.
    fn number(&mut self, look: &Look) -> usize {
        let (mut form, mut font, mut applied) = (0, 0, None);
        if let Some(text) = &look.form {
            let known = self.forms.iter().find(|(_, known)| known == text);
            form = known.map_or(0, |(number, _)| *number);
            if form == 0 {
                let last = self.forms.iter().map(|(number, _)| *number).max();
                // The numbers up to 163 are those of Excel itself.
                form = last.unwrap_or(0).max(163) + 1;
                self.forms.push((form, text.clone()));
            }
            applied = Some("applyNumberFormat");
        }
        if look.bold {
            let known = self.font_texts.iter().position(|text| *text == self.bold);
            font = known.unwrap_or_else(|| {
                self.font_texts.push(self.bold.clone());
                self.font_texts.len() - 1
            });
            applied = Some("applyFont");
        }
        let Some(applied) = applied else {
            return 0;
        };
        let (form, font) = (form.to_string(), font.to_string());
        let written = [
            ("numFmtId", &*form),
            ("fontId", &*font),
            ("fillId", "0"),
            ("borderId", "0"),
            ("xfId", "0"),
            (applied, "1"),
        ];
        let written = written.map(|(name, value)| (name.to_string(), value.to_string()));
        let wanted = sorted(written.to_vec());
        let known = self
            .looks
            .iter()
            .position(|one| one.as_ref() == Some(&wanted));
        known.unwrap_or_else(|| {
            self.looks.push(Some(wanted));
            self.looks.len() - 1
        })
    }

    /// The styles with those that were added.
    fn changed(mut self) -> String {
        let prefix = self.cells.prefix.clone();
        let (forms, fonts, looks) = self.known;
        if self.forms.len() > forms {
            let count = self.forms.len().to_string();
            let added = self.forms[forms..].iter().map(|(number, text)| {
                let text = escape(&**text);
                format!("<{prefix}numFmt numFmtId=\"{number}\" formatCode=\"{text}\"/>")
            });
            let added: String = added.collect();
            match self.markup.section("numFmts").cloned() {
                Some(list) => {
                    self.markup.set(&list, "count", &count);
                    self.markup.add_inside(&list, added);
                }
                None => self.markup.add_first(format!(
                    "<{prefix}numFmts count=\"{count}\">{added}</{prefix}numFmts>"
                )),
            }
        }
        if self.font_texts.len() > fonts {
            let added = self.font_texts[fonts..].iter();
            let added = added.map(|text| format!("<{prefix}font>{text}</{prefix}font>"));
            let count = self.font_texts.len().to_string();
            self.markup.add_inside(&self.fonts, added.collect());
            self.markup.set(&self.fonts, "count", &count);
        }
        if self.looks.len() > looks {
            let added = self.looks[looks..].iter().flatten().map(|look| {
                let attributes = look.iter();
                let attributes = attributes.map(|(name, value)| format!(" {name}=\"{value}\""));
                format!("<{prefix}xf{}/>", attributes.collect::<String>())
            });
            let count = self.looks.len().to_string();
            self.markup.add_inside(&self.cells, added.collect());
            self.markup.set(&self.cells, "count", &count);
        }
        self.markup.changed()
    }
}

/// Attributes in one order, whoever wrote them: that in which Excel writes those of a look.
fn sorted(mut pairs: Vec<(String, String)>) -> Vec<(String, String)> {
    let order = ["numFmtId", "fontId", "fillId", "borderId", "xfId"];
    pairs.sort_by_key(|(name, _)| {
        let place = order.iter().position(|known| known == name);
        (place.unwrap_or(order.len()), name.clone())
    });
    pairs
}

/// The table of the texts of a workbook, which its cells name by their numbers.
struct Texts {
    text: String,
    /// The outermost element, and the tag that opens it.
    prefix: String,
    open: Range<usize>,
    /// Where each text is, with its tags.
    entries: Vec<Range<usize>>,
}

impl Texts {
    fn read(bytes: Vec<u8>) -> Kept<Texts> {
        let unread = |why: &str| format!("its texts cannot be read: {why}");
        let mut text = String::from_utf8(bytes).map_err(|_| unread("they are not UTF-8"))?;
        if text.starts_with('\u{feff}') {
            text.drain(..'\u{feff}'.len_utf8());
        }
        let mut reader = Reader::from_str(&text);
        let (mut depth, mut entry) = (0, None);
        let (mut outermost, mut entries) = (None, Vec::new());
        loop {
            let start = reader.buffer_position() as usize;
            let event = reader.read_event();
            let event = event.map_err(|err| unread(&err.to_string()))?;
            let place = start..reader.buffer_position() as usize;
            match event {
                Event::Start(tag) | Event::Empty(tag) if depth == 0 => {
                    let name = tag.name().as_ref().to_string();
                    let local = tag.local_name().as_ref().len();
                    outermost = Some((name[..name.len() - local].to_string(), place.clone()));
                    // An empty table has no tag that closes it.
                    depth = usize::from(!text[place].ends_with("/>"));
                }
                Event::Start(tag) => {
                    if depth == 1 && tag.local_name().as_ref() == "si" {
                        entry = Some(start);
                    }
                    depth += 1;
                }
                Event::Empty(tag) if depth == 1 && tag.local_name().as_ref() == "si" => {
                    entries.push(place);
                }
                Event::End(_) => {
                    depth -= 1;
                    if depth == 1 {
                        entries.extend(entry.take().map(|start| start..place.end));
                    }
                }
                Event::Eof => break,
                _ => {}
            }
        }
        let (prefix, open) = outermost.ok_or_else(|| unread("there are none"))?;
        match depth {
            0 => Ok(Texts {
                text,
                prefix,
                open,
                entries,
            }),
            _ => Err(unread("they are cut off")),
        }
    }

    /// The table with the texts of another, which take the places of those that are not used
    /// any more, and the number that each of them has in it.
    fn with(&self, others: &Texts, used: &[bool]) -> (String, Vec<usize>) {
        let prefix = &self.prefix;
        let entry = |place: &Range<usize>| -> Cow<str> {
            let text = &others.text[place.clone()];
            if prefix.is_empty() {
                return text.into();
            }
            // In what is written here, `<` stands only where a tag begins.
            let opened = text.replace('<', &format!("<{prefix}"));
            opened
                .replace(&format!("<{prefix}/"), &format!("</{prefix}"))
                .into()
        };
        let last = used
            .iter()
            .rposition(|used| *used)
            .map_or(0, |last| last + 1);
        let mut new = others.entries.iter();
        let mut numbers = Vec::with_capacity(others.entries.len());
        let mut entries = String::with_capacity(self.text.len() + others.text.len());
        for (number, place) in self.entries[..last].iter().enumerate() {
            if used[number] {
                entries.push_str(&self.text[place.clone()]);
            } else if let Some(place) = new.next() {
                entries.push_str(&entry(place));
                numbers.push(number);
            } else {
                entries.push_str(&format!("<{prefix}si><{prefix}t/></{prefix}si>"));
            }
        }
        for (number, place) in (last..).zip(new) {
            entries.push_str(&entry(place));
            numbers.push(number);
        }
        let count = last.max(numbers.last().map_or(0, |last| last + 1));
        let open = self.text[self.open.clone()].trim_end_matches('>');
        let open = open.trim_end_matches('/');
        let empty = format!("{open}/>").into_bytes();
        let head = Markup::read(empty).map(|mut head| {
            let root = head.root().clone();
            head.unset(&root, "count");
            head.set(&root, "uniqueCount", &count.to_string());
            head.add_inside(&root, entries);
            head.changed()
        });
        let head = head.expect("the tag has been read before");
        let first = &self.text[..self.open.start];
        (format!("{first}{head}"), numbers)
    }
}

/// Marks the texts that the cells of a sheet name.
fn mark_texts(sheet: impl Read, used: &mut [bool]) -> Kept<()> {
    let mut reader = Reader::from_reader(BufReader::with_capacity(1 << 16, sheet));
    let mut buffer = Vec::new();
    let (mut of_text, mut in_value) = (false, false);
    loop {
        buffer.clear();
        let event = reader.read_event_into(&mut buffer);
        match event.map_err(|err| err.to_string())? {
            Event::Start(tag) => match tag.local_name().as_ref() {
                "c" => {
                    let kind = tag.try_get_attribute("t").ok().flatten();
                    of_text = kind.is_some_and(|kind| *kind.value == *"s");
                }
                "v" => in_value = of_text,
                _ => {}
            },
            Event::Text(text) if in_value => {
                let number = text.trim().parse::<usize>().ok();
                if let Some(used) = number.and_then(|number| used.get_mut(number)) {
                    *used = true;
                }
            }
            Event::End(_) => in_value = false,
            Event::Eof => return Ok(()),
            _ => {}
        }
    }
}

/// Copies a sheet that was just written, with the numbers that its styles and its texts have in
/// the workbook that it goes into.
fn copy_sheet(
    from: impl Read,
    to: &mut impl Write,
    styles: &[usize],
    texts: &[usize],
    selected: bool,
) -> io::Result<()> {
    let mut from = BufReader::with_capacity(1 << 16, from);
    let (mut piece, mut other) = (Vec::new(), Vec::new());
    let mut of_text = false;
    let unknown = || io::Error::other("the new sheet is not as it was expected");
    loop {
        // All up to the end of a tag: the text before it, and the tag.
        piece.clear();
        if from.read_until(b'>', &mut piece)? == 0 {
            return Ok(());
        }
        let place = if piece.starts_with(b"<c ") {
            of_text = memchr::memmem::find(&piece, b" t=\"s\"").is_some();
            let number = memchr::memmem::find(&piece, b" s=\"").map(|at| at + 4);
            number.filter(|_| !styles.is_empty()).map(|at| (at, styles))
        } else if of_text && piece.ends_with(b"</v>") {
            of_text = false;
            Some((0, texts))
        } else if !selected && piece.starts_with(b"<sheetView ") {
            let chosen = b" tabSelected=\"1\"";
            if let Some(at) = memchr::memmem::find(&piece, chosen) {
                piece.drain(at..at + chosen.len());
            }
            None
        } else {
            None
        };
        let Some((start, numbers)) = place else {
            to.write_all(&piece)?;
            continue;
        };
        let digits = piece[start..]
            .iter()
            .take_while(|byte| byte.is_ascii_digit());
        let end = start + digits.count();
        let number = std::str::from_utf8(&piece[start..end]).ok();
        let number = number.and_then(|number| number.parse::<usize>().ok());
        let number = number.and_then(|number| numbers.get(number));
        other.clear();
        other.extend_from_slice(&piece[..start]);
        write!(other, "{}", number.ok_or_else(unknown)?)?;
        other.extend_from_slice(&piece[end..]);
        to.write_all(&other)?;
    }
}

#[cfg(test)]
mod tests;
