//! Reads Parquet files. The rows of a row group are read in parts, on all cores. A part is read
//! in two steps where that saves work: first the columns that the conditions of the query look
//! at, and then the others, of the rows that have passed.

use std::path::Path;
use std::sync::Arc;

use arrow::array::{ArrayRef, BooleanArray, BooleanBufferBuilder, Int64Array};
use arrow::compute::FilterBuilder;
use arrow::datatypes::{DataType as ArrowType, Schema as ArrowSchema};
use biggo_plan::{BinaryOp, DataType, ExprKind, Field, Scan};
use parquet::arrow::ProjectionMask;
use parquet::arrow::arrow_reader::{
    ArrowReaderMetadata, ArrowReaderOptions, ParquetRecordBatchReaderBuilder, RowSelection,
    RowSelector,
};
use parquet::basic::{Encoding, Type};
use parquet::errors::ParquetError;
use parquet::file::metadata::RowGroupMetaData;

use crate::packed::not_packed;
use crate::scan::{BATCH_ROWS, Batches, Piece, Pieces, Shape, changed, declared, watched};
use crate::shared::Shared;
use crate::{Error, Result, row_groups};

/// About how many bytes a part takes once it is decoded, unless a batch takes more. A part of a
/// row group reads the dictionaries of its columns again, which costs little for a large one.
const PART_BYTES: usize = 32 << 20;

/// Where fewer than one row in so many passes the conditions, the other columns are decoded
/// for those rows alone. Else to pick them costs more than to decode them all.
const RARE: usize = 16;

/// The columns of a batch, and how many rows it has.
type Decoded = (Vec<ArrayRef>, usize);

pub(crate) fn pieces(scan: &Scan, shape: &Arc<Shape>) -> Result<Pieces> {
    pieces_of(&scan.path, shape)
}

fn pieces_of(path: &Path, shape: &Arc<Shape>) -> Result<Pieces> {
    let source = Shared::open(path, &shape.file)?;
    // The footer describes the whole file. It is read once and shared by the pieces.
    let metadata = ArrowReaderMetadata::load(&source, ArrowReaderOptions::new());
    if source.changed() {
        return Err(changed(&shape.file));
    }
    if metadata.is_err() {
        not_packed(path, &shape.file)?;
    }
    let metadata = metadata.map_err(unreadable(&shape.file))?;
    let fields = metadata.schema().fields().iter();
    let available: Vec<String> = fields.map(|field| field.name().clone()).collect();
    shape.places(&available)?;
    let wanted = row_groups::wanted(&metadata, shape);
    let metadata = dictionaries(metadata, shape);
    let row_groups = (0..wanted.len()).filter(move |&row_group| wanted[row_group]);
    let shape = shape.clone();
    let pieces = row_groups.flat_map(move |row_group| {
        let (source, shape, metadata) = (source.clone(), shape.clone(), metadata.clone());
        let group = metadata.metadata().row_group(row_group);
        let (rows, length) = (group.num_rows() as usize, part_rows(group, &shape));
        (0..rows).step_by(length).map(move |start| {
            let part = Part {
                source: source.clone(),
                shape: shape.clone(),
                metadata: metadata.clone(),
                row_group,
                start,
                rows: length.min(rows - start),
            };
            Box::new(move |batches: &mut Batches| {
                let written = || part.source.changed();
                watched(&part.shape.file, written, batches, |batches| {
                    part.decode(batches)
                })
            }) as Piece
        })
    });
    Ok(Box::new(pieces))
}

/// Arrow compares a dictionary with a constant by comparing each distinct value once,
/// then looking up the result by key. Other string operations want ordinary UTF-8 columns.
/// A column not used by a filter can also stay encoded while we select the passing rows.
fn keep_codes(shape: &Shape, field: &Field) -> bool {
    use BinaryOp::{Eq, Ge, Gt, Le, Lt, Ne};
    if shape.filters.is_empty() || field.ty.dtype != DataType::Str {
        return false;
    }
    shape.filters.iter().all(|filter| {
        if !filter.reads_any(|name| name == &*field.name) {
            return true;
        }
        let ExprKind::Binary(Eq | Ge | Gt | Le | Lt | Ne, left, right) = &filter.kind else {
            return false;
        };
        let pair = |column: &biggo_plan::Expr, value: &biggo_plan::Expr| {
            column.as_column() == Some(&field.name) && matches!(value.kind, ExprKind::Literal(_))
        };
        pair(left, right) || pair(right, left)
    })
}

/// Request dictionary arrays for string chunks that already use dictionary encoding.
/// Choosing the scan schema once avoids parsing the file footer again for every part.
fn dictionaries(metadata: ArrowReaderMetadata, shape: &Shape) -> ArrowReaderMetadata {
    if shape.filters.is_empty() {
        return metadata;
    }
    let mut fields = metadata.schema().fields().to_vec();
    let mut changed = false;
    for field in &mut fields {
        if field.data_type() != &ArrowType::Utf8
            || !shape
                .read
                .field(field.name())
                .is_some_and(|f| keep_codes(shape, f))
        {
            continue;
        }
        let file = metadata.metadata();
        let columns = file.file_metadata().schema_descr().columns();
        let Some(index) = columns
            .iter()
            .position(|column| matches!(column.path().parts(), [name] if name == field.name()))
        else {
            continue;
        };
        if file.row_groups().iter().all(|group| {
            let column = group.column(index);
            column.dictionary_page_offset().is_some()
                && column.page_encoding_stats_mask().is_none_or(|mask| {
                    mask.is_only(Encoding::PLAIN_DICTIONARY)
                        || mask.is_only(Encoding::RLE_DICTIONARY)
                })
        }) {
            let codes =
                ArrowType::Dictionary(Box::new(ArrowType::Int32), Box::new(ArrowType::Utf8));
            *field = Arc::new(field.as_ref().clone().with_data_type(codes));
            changed = true;
        }
    }
    if !changed {
        return metadata;
    }
    let schema = ArrowSchema::new_with_metadata(fields, metadata.schema().metadata().clone());
    let options = ArrowReaderOptions::new().with_schema(Arc::new(schema));
    ArrowReaderMetadata::try_new(metadata.metadata().clone(), options).unwrap_or(metadata)
}

fn unreadable(file: &str) -> impl Fn(ParquetError) -> Error {
    move |err| Error::new(format!("cannot read {file}: {}", Error::from(err)))
}

/// How many rows of a row group are read as one part. They are whole batches, so that the
/// batches are the same however a row group is divided.
fn part_rows(group: &RowGroupMetaData, shape: &Shape) -> usize {
    let rows = group.num_rows().max(1) as usize;
    let columns = group.columns().iter().filter(|column| {
        let name = column.column_path().parts().first();
        name.is_some_and(|name| shape.read.field(name).is_some())
    });
    let bytes = columns.map(|column| match column.column_type() {
        // A file need not say how long its texts are. Those of a dictionary are longer than
        // what it says then.
        Type::BYTE_ARRAY => {
            let texts = column.unencoded_byte_array_data_bytes();
            texts.unwrap_or(column.uncompressed_size()).max(0) as usize / rows + 4
        }
        Type::FIXED_LEN_BYTE_ARRAY | Type::INT96 => 16,
        _ => 8,
    });
    let length = PART_BYTES / bytes.sum::<usize>().max(1);
    length.max(1).div_ceil(BATCH_ROWS) * BATCH_ROWS
}

/// Some rows of a row group.
struct Part {
    source: Shared,
    shape: Arc<Shape>,
    metadata: ArrowReaderMetadata,
    row_group: usize,
    /// The first row, and how many there are.
    start: usize,
    rows: usize,
}

impl Part {
    fn decode(&self, batches: &mut Batches) -> Result<()> {
        let shape = &*self.shape;
        let fields = shape.read.fields.iter();
        let (asked, rest): (Vec<&Field>, Vec<&Field>) = fields.partition(|field| {
            let mut filters = shape.filters.iter();
            filters.any(|filter| filter.reads_any(|name| name == &*field.name))
        });
        if asked.is_empty() || rest.is_empty() {
            let fields: Vec<&Field> = shape.read.fields.iter().collect();
            for batch in self.read(&fields, self.all(), BATCH_ROWS)? {
                let (columns, rows) = batch?;
                batches.push(shape.finish(columns, rows)?);
            }
            return Ok(());
        }

        // The rows of each batch that pass, by their places in it, and their columns so far.
        // What comes before an error is still given on.
        let mut passed: Vec<(Vec<ArrayRef>, Int64Array)> = Vec::new();
        let mut failed = Ok(());
        for batch in self.read(&asked, self.all(), BATCH_ROWS)? {
            let step = batch.and_then(|(columns, rows)| shape.passing(&asked, columns, rows));
            match step {
                Ok(rows) => passed.push(rows),
                Err(err) => {
                    failed = Err(err);
                    break;
                }
            }
        }
        let kept: usize = passed.iter().map(|(_, places)| places.len()).sum();
        if kept == 0 {
            return failed;
        }
        // An error of a column that is read for few rows only may have been met too late: the
        // rows before it are to be given on. To read all rows finds its place.
        let rare = kept * RARE < self.rows;
        let mut picked = match rare.then(|| self.pick(&rest, &passed, kept)) {
            Some(Ok(columns)) => Some(columns),
            _ => None,
        };
        let mut others = match picked {
            None => Some(self.read(&rest, self.all(), BATCH_ROWS)?),
            Some(_) => None,
        };
        let mut before = 0;
        for (columns, places) in passed {
            let rows = places.len();
            let more = if let Some(others) = &mut others {
                let Some(batch) = others.next() else {
                    return Err(self.uneven());
                };
                let (all, count) = batch?;
                if rows == 0 {
                    continue;
                }
                let mut wanted = BooleanBufferBuilder::new(count);
                wanted.append_n(count, false);
                for &place in places.values() {
                    wanted.set_bit(place as usize, true);
                }
                let wanted = BooleanArray::new(wanted.finish(), None);
                let wanted = FilterBuilder::new(&wanted).optimize().build();
                let checked = all.into_iter().zip(&rest).map(|(column, field)| {
                    let column = shape.checked(field, column)?;
                    Ok(wanted.filter(&column)?)
                });
                checked.collect::<Result<Vec<ArrayRef>>>()?
            } else {
                let picked = picked.iter_mut().flatten();
                picked.map(|column| column.slice(before, rows)).collect()
            };
            before += rows;
            batches.push(shape.output(&[(&asked, &columns), (&rest, &more)], rows)?);
        }
        failed
    }

    /// The columns `fields` of the `kept` rows that have passed, in one piece.
    fn pick(
        &self,
        fields: &[&Field],
        passed: &[(Vec<ArrayRef>, Int64Array)],
        kept: usize,
    ) -> Result<Vec<ArrayRef>> {
        let starts = (self.start..).step_by(BATCH_ROWS);
        let rows = passed.iter().zip(starts).flat_map(|((_, places), start)| {
            let rows = places
                .values()
                .iter()
                .map(move |&place| start + place as usize);
            rows.map(|row| row..row + 1)
        });
        let whole = self
            .metadata
            .metadata()
            .row_group(self.row_group)
            .num_rows() as usize;
        let selection = RowSelection::from_consecutive_ranges(rows, whole);
        let mut batches = self.read(fields, selection, kept)?;
        let (columns, rows) = batches.next().ok_or_else(|| self.uneven())??;
        if rows != kept {
            return Err(self.uneven());
        }
        let checked = columns.into_iter().zip(fields);
        checked
            .map(|(column, field)| self.shape.checked(field, column))
            .collect()
    }

    fn uneven(&self) -> Error {
        Error::new(format!(
            "{} is damaged: its columns do not have the same number of rows",
            self.shape.file
        ))
    }

    /// All rows of the part.
    fn all(&self) -> RowSelection {
        vec![
            RowSelector::skip(self.start),
            RowSelector::select(self.rows),
        ]
        .into()
    }

    /// The columns `fields` of the rows that are selected, in batches of `length` rows. They
    /// have their declared types, except that a string may still be dictionary encoded.
    fn read<'a>(
        &'a self,
        fields: &'a [&Field],
        rows: RowSelection,
        length: usize,
    ) -> Result<impl Iterator<Item = Result<Decoded>> + use<'a>> {
        let shape = &*self.shape;
        let file = &shape.file;
        let (source, metadata) = (self.source.clone(), self.metadata.clone());
        let builder = ParquetRecordBatchReaderBuilder::new_with_metadata(source, metadata);
        let columns = fields.iter().map(|field| &*field.name);
        let mask = ProjectionMask::columns(builder.parquet_schema(), columns);
        let builder = builder
            .with_projection(mask)
            .with_row_groups(vec![self.row_group])
            .with_row_selection(rows)
            .with_batch_size(length);
        let builder = match shape.most() {
            usize::MAX => builder,
            most => builder.with_limit(most),
        };
        let batches = builder.build().map_err(unreadable(file))?;
        Ok(batches.map(move |batch| {
            let batch = batch.map_err(|err| unreadable(file)(err.into()))?;
            // The file stores its columns in its own order.
            let columns = fields.iter().map(|field| {
                let name = &*field.name;
                let column = batch.column_by_name(name);
                let column =
                    column.ok_or_else(|| Error::new(format!("{file} has no column `{name}`")))?;
                if let ArrowType::Dictionary(_, values) = column.data_type()
                    && **values == ArrowType::Utf8
                    && keep_codes(shape, field)
                {
                    return Ok(column.clone());
                }
                let values = declared(column, field, shape.zone).map_err(|fault| {
                    Error::new(format!("{file}: {}", fault.message(field, "column")))
                })?;
                values.ok_or_else(|| {
                    Error::new(format!(
                        "column `{name}` of {file} holds {}, which cannot be read as {}",
                        column.data_type(),
                        field.ty.dtype.with_article()
                    ))
                })
            });
            Ok((columns.collect::<Result<_>>()?, batch.num_rows()))
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::fs::File;
    use std::path::PathBuf;

    use arrow::array::{AsArray, RecordBatch, StringArray};
    use arrow::compute::concat_batches;
    use arrow::datatypes::Int64Type;
    use biggo_plan::{BinaryOp, ColType, DataType, Expr, ExprKind, Scalar};
    use parquet::arrow::ArrowWriter;

    const ROWS: usize = 3 * BATCH_ROWS + 100;

    /// Writes a file with one row group: `id` counts the rows, `name` is a text of each, and
    /// `size` a number that the row `missing` does not have.
    fn file(name: &str, missing: Option<usize>) -> PathBuf {
        let name = format!("biggo-parts-{}-{name}.parquet", std::process::id());
        let path = std::env::temp_dir().join(name);
        let ids = Int64Array::from_iter_values(0..ROWS as i64);
        let names = (0..ROWS).map(|row| Some(format!("n{}", row % 1000)));
        let names: StringArray = names.collect();
        let sizes = (0..ROWS).map(|row| (Some(row) != missing).then_some(row as i64 * 2));
        let sizes: Int64Array = sizes.collect();
        let columns: [(&str, ArrayRef); 3] = [
            ("id", Arc::new(ids)),
            ("name", Arc::new(names)),
            ("size", Arc::new(sizes)),
        ];
        let batch = RecordBatch::try_from_iter(columns).unwrap();
        let out = File::create(&path).unwrap();
        let mut writer = ArrowWriter::try_new(out, batch.schema(), None).unwrap();
        writer.write(&batch).unwrap();
        writer.close().unwrap();
        path
    }

    /// Reads the file in parts of `length` rows, as far as the first error.
    fn read(path: &Path, filters: &[Expr], length: usize) -> (Vec<RecordBatch>, Result<()>) {
        let fields = [
            ("name", DataType::Str),
            ("id", DataType::Int),
            ("size", DataType::Int),
        ];
        let fields = fields.map(|(name, dtype)| Field::new(name, ColType::required(dtype)));
        let mut shape = Shape::plain("x.parquet", fields.to_vec());
        shape.filters = filters.to_vec();
        let shape = Arc::new(shape);
        let source = Shared::open(path, "x.parquet").unwrap();
        let metadata = ArrowReaderMetadata::load(&source, ArrowReaderOptions::new()).unwrap();
        let metadata = dictionaries(metadata, &shape);
        let mut batches = Batches::default();
        for start in (0..ROWS).step_by(length) {
            let part = Part {
                source: source.clone(),
                shape: shape.clone(),
                metadata: metadata.clone(),
                row_group: 0,
                start,
                rows: length.min(ROWS - start),
            };
            let done = part.decode(&mut batches);
            batches.retain(|batch| batch.num_rows() > 0);
            if done.is_err() {
                return (batches.to_vec(), done);
            }
        }
        (batches.to_vec(), Ok(()))
    }

    /// The condition that `id` stands to `value` as `op` says.
    fn id(op: BinaryOp, value: i64) -> Expr {
        let ty = ColType::required(DataType::Int);
        let value = Expr::literal(Scalar::Int(value), ty);
        let kind = ExprKind::Binary(op, Box::new(Expr::column("id", ty)), Box::new(value));
        Expr::new(kind, ColType::required(DataType::Bool))
    }

    fn ids(batches: &[RecordBatch]) -> Vec<i64> {
        let ids = batches.iter().map(|batch| batch.column(1));
        ids.flat_map(|ids| ids.as_primitive::<Int64Type>().values().to_vec())
            .collect()
    }

    #[test]
    fn filter_encoded_text_before_turning_the_surviving_codes_into_strings() {
        let path = file("dictionary", None);
        let ty = ColType::required(DataType::Str);
        let field = Field::new("name", ty);
        let mut shape = Shape::plain("x.parquet", vec![field.clone()]);
        let filter = |op| {
            Expr::new(
                ExprKind::Binary(
                    op,
                    Box::new(Expr::column("name", ty)),
                    Box::new(Expr::literal(Scalar::Str("n123".into()), ty)),
                ),
                ColType::required(DataType::Bool),
            )
        };
        shape.filters = vec![filter(BinaryOp::Eq)];
        let source = Shared::open(&path, "x.parquet").unwrap();
        let metadata = ArrowReaderMetadata::load(&source, ArrowReaderOptions::new()).unwrap();
        let metadata = dictionaries(metadata, &shape);
        let part = Part {
            source,
            shape: Arc::new(shape),
            metadata,
            row_group: 0,
            start: 0,
            rows: ROWS,
        };
        let fields = [&field];
        let (columns, rows) = part
            .read(&fields, part.all(), BATCH_ROWS)
            .unwrap()
            .next()
            .unwrap()
            .unwrap();
        assert!(matches!(columns[0].data_type(), ArrowType::Dictionary(..)));
        let (kept, places) = part.shape.passing(&fields, columns, rows).unwrap();
        assert!(matches!(kept[0].data_type(), ArrowType::Dictionary(..)));
        assert_eq!(places.values()[0], 123);
        let mut batches = Batches::default();
        part.decode(&mut batches).unwrap();
        assert_eq!(
            batches.iter().map(RecordBatch::num_rows).sum::<usize>(),
            (123..ROWS).step_by(1000).count()
        );
        for batch in batches.iter() {
            let names = batch.column(0).as_string::<i32>();
            assert!(names.iter().all(|name| name == Some("n123")));
        }
        for op in [BinaryOp::Eq, BinaryOp::Ge, BinaryOp::Ne] {
            let (batches, done) = read(&path, &[filter(op)], BATCH_ROWS);
            done.unwrap();
            let expected = (0..ROWS as i64).filter(|row| {
                let name = format!("n{}", row % 1000);
                match op {
                    BinaryOp::Eq => name == "n123",
                    BinaryOp::Ge => name.as_str() >= "n123",
                    _ => name != "n123",
                }
            });
            assert_eq!(ids(&batches), expected.collect::<Vec<_>>());
        }
        drop(part);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn null_dictionary_keys_and_fallback_for_string_operations() {
        use arrow::array::DictionaryArray;
        use arrow::datatypes::Int32Type;
        let ty = ColType::nullable(DataType::Str);
        let field = Field::new("name", ty);
        let mut shape = Shape::plain("x.parquet", vec![field.clone()]);
        let words: DictionaryArray<Int32Type> =
            [Some("north"), None, Some("south")].into_iter().collect();
        let where_name = |op| {
            Expr::new(
                ExprKind::Binary(
                    op,
                    Box::new(Expr::literal(Scalar::Str("north".into()), ty)),
                    Box::new(Expr::column("name", ty)),
                ),
                ColType::nullable(DataType::Bool),
            )
        };
        shape.filters = vec![where_name(BinaryOp::Ne)];
        assert!(keep_codes(&shape, &field));
        let result = shape.finish(vec![Arc::new(words)], 3).unwrap();
        assert_eq!(
            result.column(0).as_string::<i32>(),
            &StringArray::from(vec!["south"])
        );
        shape.filters.push(where_name(BinaryOp::Add));
        assert!(!keep_codes(&shape, &field));
    }

    #[test]
    fn the_length_of_the_parts_changes_nothing() {
        let path = file("lengths", None);
        let (all, done) = read(&path, &[], ROWS);
        done.unwrap();
        assert_eq!(all.len(), 4);
        let all = concat_batches(&all[0].schema(), &all).unwrap();
        // No condition; one that most rows pass, one that few pass, some of them in the last
        // batch, one that a single row passes, and one that none does.
        use BinaryOp::{Eq, Ge, Lt, Ne};
        let few = ROWS as i64 - 200;
        let cases: [(Vec<Expr>, Vec<i64>); 5] = [
            (vec![], (0..ROWS as i64).collect()),
            (
                vec![id(Ne, 7), id(Lt, few)],
                (0..few).filter(|&row| row != 7).collect(),
            ),
            (vec![id(Ge, few)], (few..ROWS as i64).collect()),
            (vec![id(Eq, 40_000)], vec![40_000]),
            (vec![id(Lt, 0)], vec![]),
        ];
        for (filters, expected) in cases {
            let (whole, done) = read(&path, &filters, ROWS);
            done.unwrap();
            assert_eq!(ids(&whole), expected);
            for batch in &whole {
                let places = batch.column(1).as_primitive::<Int64Type>().clone();
                let rows = arrow::compute::take_record_batch(&all, &places).unwrap();
                assert_eq!(batch, &rows);
            }
            for length in [BATCH_ROWS, 2 * BATCH_ROWS] {
                let (parts, done) = read(&path, &filters, length);
                done.unwrap();
                assert_eq!(parts, whole);
            }
        }
        std::fs::remove_file(path).unwrap();
    }

    /// What another program does to a file must not mix its new rows with the old ones.
    #[test]
    fn a_file_that_changes_is_not_mixed_with_what_it_was() {
        let path = file("changes", None);
        let shape = Shape::plain(
            "x.parquet",
            vec![Field::new("id", ColType::required(DataType::Int))],
        );
        let shape = Arc::new(shape);
        let sum = |pieces: Pieces| -> Result<i64> {
            let mut batches = Batches::default();
            for piece in pieces {
                piece(&mut batches)?;
            }
            let ids = batches.iter().map(|batch| batch.column(0));
            let ids = ids.flat_map(|ids| ids.as_primitive::<Int64Type>().values().to_vec());
            Ok(ids.sum())
        };
        let all = (0..ROWS as i64).sum();
        assert_eq!(sum(pieces_of(&path, &shape).unwrap()), Ok(all));

        // Another file in its place: the query reads the one that it opened.
        let begun = pieces_of(&path, &shape).unwrap();
        let other = file("other", None);
        let bytes = std::fs::read(&other).unwrap();
        std::fs::write(&other, &bytes[..bytes.len() / 2]).unwrap();
        // Windows does not let a file be replaced while it is open.
        if std::fs::rename(&other, &path).is_ok() {
            assert_eq!(sum(begun), Ok(all));
        }

        // The file itself, written again.
        std::fs::write(&path, &bytes).unwrap();
        let begun = pieces_of(&path, &shape).unwrap();
        std::fs::write(&path, &bytes[..bytes.len() / 2]).unwrap();
        let message = sum(begun).unwrap_err().to_string();
        assert_eq!(
            message,
            "another program changed x.parquet while it was being read"
        );
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn the_rows_before_an_error_are_given_on() {
        let before = 2 * BATCH_ROWS as i64;
        let path = file("missing", Some(before as usize + 5));
        // Of the batch with the error no row is given on, not even those before it.
        use BinaryOp::{Ge, Ne};
        for (filter, expected) in [
            (id(Ne, 7), before - 1),
            (id(Ge, before - 20), 20),
            (id(Ge, before + 1), 0),
        ] {
            for length in [BATCH_ROWS, 2 * BATCH_ROWS, ROWS] {
                let (batches, done) = read(&path, std::slice::from_ref(&filter), length);
                assert_eq!(ids(&batches).len() as i64, expected);
                let message = done.unwrap_err().to_string();
                assert!(
                    message.starts_with("column `size` of x.parquet has missing"),
                    "{message}"
                );
            }
        }
        std::fs::remove_file(path).unwrap();
    }
}
