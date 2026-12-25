//! A guess at the key of two files: the column, or the few columns together,
//! that tell the records of each file apart and pair them best.
//!
//! Only the start of each file is read, as for the preview. A key must have
//! no empty and no repeated value there. Among such keys, the values decide
//! first: records are paired by the key, and the more their other columns
//! agree, the better it is. A row number stops pairing the same records once
//! a record is added, and a time of update pairs none that changed. The
//! names of the columns (番号, コード, ID…) decide between keys that pair
//! the records about equally well.
//!
//! It is only a guess: the screen shows it as one, and nothing is compared
//! until the user starts it.

use std::collections::{HashMap, HashSet};
use std::hash::{BuildHasher, Hasher};

use crate::columns::ColumnMapping;
use crate::error::LoadError;
use crate::pipeline::SideInput;
use crate::preview::read_start;
use crate::table::Table;

/// Keys that reach this share of the best one's score pair the records about
/// as well as it: a few renumbered employees do not rule the number out.
const ABOUT_AS_GOOD: f64 = 0.9;
/// A row number has to do as well as the best one: records added near the
/// end put only a few of its pairs wrong.
const ROW_NUMBER_AS_GOOD: f64 = 0.99;
/// With both files read whole, a key not named like one must pair at least
/// this share of the records.
const FEWEST_PAIRED: f64 = 0.1;
/// A numbered column with this share of different values is a key with a few
/// records repeated by mistake, not a part of a longer key.
const NEARLY_UNIQUE: f64 = 0.95;

// Limits that keep the guess quick on files of very many columns or records.
const MAX_SINGLES: usize = 40;
const MAX_PARTS: usize = 12;
const MAX_COMBINED: usize = 3;
const MAX_COMBINATIONS: usize = 40;
const SAMPLED_RECORDS: usize = 1000;
const SAMPLED_COLUMNS: usize = 200;

/// Reads the start of both files and guesses the key: names of columns both
/// files have, or none when nothing there looks like a key.
pub fn guess_key(left: &SideInput, right: &SideInput) -> Result<Vec<String>, LoadError> {
    let (l, l_whole) = read_start(&left.path, &left.options)?;
    let (r, r_whole) = read_start(&right.path, &right.options)?;
    Ok(guess(&l, &r, l_whole && r_whole))
}

// ---- names of columns --------------------------------------------------------

/// What the name of a column says about its part in a key.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Name {
    /// The number or code of a thing: 社員番号, 部署コード, user_id.
    Number,
    /// The number of the row or of a detail line: No, 連番, 枝番.
    Row,
    /// The day or period a record is for: 発令日, 対象年月.
    Period,
    /// 区分, 種別, 項目, 続柄.
    Sort,
    /// 氏名, 資格名.
    Title,
    Other,
    /// When the record was written: 更新日時, created_at.
    Stamp,
}

/// Lower case, with full-width letters, digits and signs as half-width.
fn plain(name: &str) -> String {
    name.trim()
        .chars()
        .map(|c| match c {
            '\u{FF01}'..='\u{FF5E}' => char::from_u32(c as u32 - 0xFEE0).unwrap_or(c),
            '№' => '#',
            _ => c,
        })
        .collect::<String>()
        .to_lowercase()
}

fn name_of(name: &str) -> Name {
    let n = plain(name);
    let has = |words: &[&str]| words.iter().any(|w| n.contains(w));
    let ends = |words: &[&str]| words.iter().any(|w| n.ends_with(w));
    // An id at the end of the name, not inside a word (userid is not one).
    let ends_word = |words: &[&str]| {
        words.iter().any(|w| n.strip_suffix(w).is_some_and(|rest| !rest.ends_with(|c: char| c.is_ascii_alphabetic())))
    };
    let written = ["更新", "登録", "作成", "出力", "取込", "抽出", "処理"]
        .iter()
        .any(|w| n.find(w).is_some_and(|i| ["日", "時", "年月日"].iter().any(|t| n[i + w.len()..].starts_with(t))));
    if written || has(&["タイムスタンプ", "timestamp", "update", "created", "modified"]) {
        return Name::Stamp;
    }
    // Numbers, but not of the record; and a day that is the person's.
    if has(&["電話", "携帯", "fax", "郵便", "口座", "phone", "mail", "zip", "生年月日", "誕生", "birth"])
    {
        return Name::Other;
    }
    if ["#", "no", "no.", "行", "seq", "seq."].contains(&n.as_str())
        || has(&["連番", "枝番", "行番", "行no", "通番", "通し番号", "項番", "明細番号", "明細no"])
    {
        return Name::Row;
    }
    if has(&["番号", "コード", "ｺｰﾄﾞ", "キー"]) || ends_word(&["id", "no", "no.", "code", "key", "cd"]) {
        return Name::Number;
    }
    if ends(&["日", "日付", "日時", "年月", "年度", "年", "月", "期"])
        || has(&["開始"])
        || ends_word(&["date", "month", "year"])
    {
        return Name::Period;
    }
    if ends(&["名", "名称"]) || ends_word(&["name"]) {
        return Name::Title;
    }
    if has(&["区分", "種別", "種類", "分類", "続柄", "項目", "科目"]) || ends_word(&["type", "kind"]) {
        return Name::Sort;
    }
    Name::Other
}

/// How unlikely the columns are to make a key together; the least first. One
/// number with the day it is for is the usual case (社員番号 and 発令日).
fn unlikeliness(names: &[Name]) -> u32 {
    let numbers = names.iter().filter(|&&n| n == Name::Number).count() as u32;
    let rest: u32 = names
        .iter()
        .map(|n| match n {
            Name::Number => 0,
            Name::Row | Name::Period => 1,
            Name::Sort => 2,
            Name::Title => 4,
            Name::Other | Name::Stamp => 6,
        })
        .sum();
    // Another code may be a mere attribute (部署コード), but comes before the
    // name of the same thing; no number at all is rare.
    rest + match numbers {
        0 => 6,
        n => 3 * (n - 1),
    }
}

// ---- values --------------------------------------------------------------------

/// The values of the columns both files have, as hashes: two values that
/// happen to share one do no harm to a guess.
struct Values {
    rows: usize,
    cols: usize,
    cells: Vec<u64>,
    /// Columns with a record without a value.
    empty: Vec<bool>,
}

impl Values {
    fn read(t: &Table, cols: &[usize], hasher: &ahash::RandomState) -> Values {
        let mut v = Values {
            rows: t.len(),
            cols: cols.len(),
            cells: Vec::with_capacity(t.len() * cols.len()),
            empty: vec![false; cols.len()],
        };
        let mut spans = Vec::new();
        for r in 0..t.len() {
            t.split(r, usize::MAX, &mut spans);
            for (i, &c) in cols.iter().enumerate() {
                let value = t.value(r, spans[c]);
                v.empty[i] |= value.is_empty();
                v.cells.push(hasher.hash_one(value.as_bytes()));
            }
        }
        v
    }

    fn row(&self, r: usize) -> &[u64] {
        &self.cells[r * self.cols..(r + 1) * self.cols]
    }

    fn key(&self, r: usize, key: &[usize], hasher: &ahash::RandomState) -> u64 {
        let row = self.row(r);
        let mut h = hasher.build_hasher();
        key.iter().for_each(|&c| h.write_u64(row[c]));
        h.finish()
    }

    /// Whether no two records have the same values of `key`.
    fn tells_apart(&self, key: &[usize], hasher: &ahash::RandomState) -> bool {
        let mut seen = HashSet::with_capacity(self.rows);
        (0..self.rows).all(|r| seen.insert(self.key(r, key, hasher)))
    }

    fn different(&self, col: usize) -> usize {
        (0..self.rows).map(|r| self.row(r)[col]).collect::<HashSet<_>>().len()
    }
}

struct Files {
    left: Values,
    right: Values,
    /// Both files were read whole, so that a record without its counterpart
    /// here has none.
    whole: bool,
    hasher: ahash::RandomState,
}

impl Files {
    fn tells_apart(&self, key: &[usize]) -> bool {
        self.left.tells_apart(key, &self.hasher) && self.right.tells_apart(key, &self.hasher)
    }

    /// How well `key` pairs the records, from 0 (it pairs none) to 1 (every
    /// record of the shorter file, with every value the same).
    fn score(&self, key: &[usize]) -> f64 {
        let (l, r) = (&self.left, &self.right);
        let at: HashMap<u64, usize> = (0..r.rows).map(|i| (r.key(i, key, &self.hasher), i)).collect();
        let pairs: Vec<(usize, usize)> =
            (0..l.rows).filter_map(|i| at.get(&l.key(i, key, &self.hasher)).map(|&j| (i, j))).collect();
        if pairs.is_empty() {
            return 0.0;
        }
        let (mut same, mut all) = (0usize, 0usize);
        for &(i, j) in pairs.iter().step_by(pairs.len().div_ceil(SAMPLED_RECORDS)) {
            let (a, b) = (l.row(i), r.row(j));
            for c in (0..l.cols).step_by(l.cols.div_ceil(SAMPLED_COLUMNS)) {
                same += usize::from(a[c] == b[c]);
                all += 1;
            }
        }
        let agree = same as f64 / all as f64;
        // From the starts of two large files in different orders, few of the
        // records are in both: only how well those agree says something.
        let paired = if self.whole { pairs.len() as f64 / l.rows.min(r.rows) as f64 } else { 1.0 };
        if paired < FEWEST_PAIRED {
            return 0.0;
        }
        agree * paired
    }
}

// ---- the guess -------------------------------------------------------------------

struct Candidate {
    /// Columns, by their place among the columns both files have.
    key: Vec<usize>,
    score: f64,
}

/// `whole`: the tables are the whole files, not only their starts.
fn guess(left: &Table, right: &Table, whole: bool) -> Vec<String> {
    let Ok(mapping) = ColumnMapping::by_name(&left.headers, &right.headers) else { return Vec::new() };
    if left.is_empty() || right.is_empty() || mapping.pairs.is_empty() {
        return Vec::new();
    }
    let hasher = ahash::RandomState::new();
    let lcols: Vec<usize> = mapping.pairs.iter().map(|p| p.left as usize).collect();
    let rcols: Vec<usize> = mapping.pairs.iter().map(|p| p.right as usize).collect();
    let files =
        Files { left: Values::read(left, &lcols, &hasher), right: Values::read(right, &rcols, &hasher), whole, hasher };
    let names: Vec<Name> = lcols.iter().map(|&c| name_of(&left.headers[c])).collect();
    let key = guess_columns(&files, &names);
    key.into_iter().map(|c| left.headers[lcols[c]].clone()).collect()
}

fn guess_columns(files: &Files, names: &[Name]) -> Vec<usize> {
    let filled: Vec<usize> = (0..names.len()).filter(|&c| !files.left.empty[c] && !files.right.empty[c]).collect();
    let (mut singles, shared): (Vec<usize>, Vec<usize>) = filled.iter().partition(|&&c| files.tells_apart(&[c]));
    // Those likelier to be a key first, as only so many are looked at.
    singles.sort_by_key(|&c| (names[c], c));
    singles.truncate(MAX_SINGLES);
    let singles: Vec<Candidate> =
        singles.into_iter().map(|c| Candidate { key: vec![c], score: files.score(&[c]) }).collect();
    let best = singles.iter().map(|c| c.score).fold(0.0, f64::max);
    // With a number that does, columns together are not looked for.
    let number = |c: &Candidate| names[c.key[0]] == Name::Number && c.score > 0.0 && c.score >= best * ABOUT_AS_GOOD;
    let combined = if singles.iter().any(number) { Vec::new() } else { combinations(files, names, &shared, best) };
    let best = combined.iter().map(|c| c.score).fold(best, f64::max);

    if best == 0.0 {
        // Nothing pairs the records: they may have none in common. A number
        // is the key all the same; of the starts of large files, so is the
        // first column that tells the records apart.
        let first =
            |ok: &dyn Fn(Name) -> bool| singles.iter().filter(|c| ok(names[c.key[0]])).map(|c| c.key.clone()).min();
        return first(&|n| n == Name::Number)
            .or_else(|| if files.whole { None } else { first(&|n| n != Name::Stamp) })
            .unwrap_or_default();
    }
    let good = |c: &&Candidate| {
        let row = c.key.len() == 1 && names[c.key[0]] == Name::Row;
        c.score > 0.0 && c.score >= best * if row { ROW_NUMBER_AS_GOOD } else { ABOUT_AS_GOOD }
    };
    let single = |want: &dyn Fn(Name) -> bool| {
        singles.iter().filter(good).filter(|c| want(names[c.key[0]])).min_by_key(|c| c.key[0])
    };
    // A number, then a row number. Of another column and of columns together,
    // the one starting further to the left: keys are the first columns of a
    // table. A time of writing only when there is nothing else.
    let found = single(&|n| n == Name::Number).or_else(|| single(&|n| n == Name::Row)).or_else(|| {
        let other = single(&|n| !matches!(n, Name::Number | Name::Row | Name::Stamp));
        let together = combined.iter().find(good);
        [other, together].into_iter().flatten().min_by_key(|c| c.key[0])
    });
    found.or_else(|| single(&|n| n == Name::Stamp)).map(|c| c.key.clone()).unwrap_or_default()
}

/// Columns that tell the records apart only together, the likeliest first:
/// two of them, or three when no two pair the records well.
fn combinations(files: &Files, names: &[Name], shared: &[usize], best_single: f64) -> Vec<Candidate> {
    struct Part {
        col: usize,
        /// Different values in the left file and in the right one.
        different: [usize; 2],
    }
    let rows = [files.left.rows, files.right.rows];
    let mut parts: Vec<Part> = shared
        .iter()
        .filter(|&&c| !matches!(names[c], Name::Other | Name::Stamp))
        .map(|&col| Part { col, different: [files.left.different(col), files.right.different(col)] })
        .filter(|p| p.different != [1, 1])
        .collect();
    let nearly_unique = |p: &Part| {
        (0..2).all(|s| p.different[s] + 1 >= rows[s] || p.different[s] as f64 >= rows[s] as f64 * NEARLY_UNIQUE)
    };
    if parts.iter().any(|p| names[p.col] == Name::Number && nearly_unique(p)) {
        return Vec::new();
    }
    parts.sort_by_key(|p| (names[p.col], p.col));
    parts.truncate(MAX_PARTS);
    parts.sort_by_key(|p| p.col);
    let mut best = best_single;
    for size in 2..=MAX_COMBINED {
        let mut keys: Vec<Vec<usize>> = Vec::new();
        for set in 0u32..1 << parts.len() {
            if set.count_ones() as usize != size {
                continue;
            }
            let chosen = || parts.iter().enumerate().filter(|(i, _)| set >> i & 1 == 1).map(|(_, p)| p);
            // Too few different values cannot tell so many records apart.
            let enough = |s: usize| chosen().map(|p| p.different[s] as f64).product::<f64>() >= rows[s] as f64;
            if enough(0) && enough(1) {
                keys.push(chosen().map(|p| p.col).collect());
            }
        }
        keys.sort_by_cached_key(|k| (unlikeliness(&k.iter().map(|&c| names[c]).collect::<Vec<_>>()), k.clone()));
        let found: Vec<Candidate> = keys
            .into_iter()
            .filter(|k| files.tells_apart(k))
            .take(MAX_COMBINATIONS)
            .map(|key| Candidate { score: files.score(&key), key })
            .collect();
        best = found.iter().map(|c| c.score).fold(best, f64::max);
        if found.iter().any(|c| c.score > 0.0 && c.score >= best * ABOUT_AS_GOOD) {
            return found;
        }
    }
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::table::LoadOptions;

    fn table(rows: &[Vec<String>]) -> Table {
        let text: String = rows.iter().map(|r| r.join(",") + "\n").collect();
        Table::from_bytes("t.csv", text.into_bytes(), &LoadOptions::default()).unwrap()
    }

    fn rows(head: &str, n: usize, record: impl Fn(usize) -> String) -> Vec<Vec<String>> {
        let cut = |s: &str| s.split(',').map(str::to_string).collect::<Vec<_>>();
        std::iter::once(cut(head)).chain((0..n).map(|i| cut(&record(i)))).collect()
    }

    fn key(left: &[Vec<String>], right: &[Vec<String>], whole: bool) -> Vec<String> {
        guess(&table(left), &table(right), whole)
    }

    /// The right file: `change` applied to each record, in another order.
    fn changed(left: &[Vec<String>], change: impl Fn(usize, &mut Vec<String>)) -> Vec<Vec<String>> {
        let mut out = left.to_vec();
        out[1..].iter_mut().enumerate().for_each(|(i, r)| change(i, r));
        out[1..].reverse();
        out
    }

    #[test]
    fn names_tell_what_a_column_is() {
        for (want, names) in [
            (Name::Number, &["社員番号", "部署コード", "user_id", "社員ＮＯ", "EMP NO.", "銀行ｺｰﾄﾞ", "ＩＤ"][..]),
            (Name::Row, &["No", "Ｎｏ．", "連番", "枝番", "行番号", "#", "№"]),
            (Name::Period, &["発令日", "対象年月", "年度", "適用開始", "start_date"]),
            (Name::Sort, &["発令区分", "続柄", "給与項目"]),
            (Name::Title, &["氏名", "資格名", "給与項目名", "name"]),
            (Name::Stamp, &["更新日時", "登録日", "最終更新日", "created_at", "処理年月日"]),
            (Name::Other, &["給与", "電話番号", "郵便番号", "生年月日", "userid", "列1"]),
        ] {
            for n in names {
                assert_eq!(name_of(n), want, "{n}");
            }
        }
        // The month a payment is processed for is not the time of writing.
        assert_eq!(name_of("処理年月"), Name::Period);
    }

    #[test]
    fn a_number_is_the_key_though_a_few_were_renumbered() {
        let left = rows("氏名,社員番号,給与", 200, |i| format!("氏名{i},E{i:04},{}", 300 + i % 9));
        let right = changed(&left, |i, r| {
            if i % 20 == 0 {
                r[1] = format!("X{i}");
            }
            if i % 7 == 0 {
                r[2] = "999".into();
            }
        });
        assert_eq!(key(&left, &right, true), ["社員番号"]);
    }

    #[test]
    fn a_row_number_is_the_key_only_while_it_pairs_the_same_records() {
        let body = |i: usize| format!("E{i:04},氏名{i},{}", i % 5);
        let left = rows("No,社員番号,氏名,部署", 100, |i| format!("{},{}", i + 1, body(i)));
        // One record added at the top.
        let right = rows("No,社員番号,氏名,部署", 101, |i| format!("{},{}", i + 1, body((i + 100) % 101)));
        assert_eq!(key(&left, &right, true), ["社員番号"]);
        // The number of the thing itself, headed only No.
        let left = rows("No,品名,単価", 100, |i| format!("{},品{},{}", i + 1, i % 30, i * 10));
        let right = changed(&left, |i, r| r[2] = format!("{}", i * 10 + i % 2));
        assert_eq!(key(&left, &right, true), ["No"]);
        // Without another key, a row number still moves with a record added.
        let body = |i: usize| format!("氏名{i},{}", i % 5);
        let left = rows("No,氏名,部署", 100, |i| format!("{},{}", i + 1, body(i)));
        let right = rows("No,氏名,部署", 101, |i| format!("{},{}", i + 1, body((i + 100) % 101)));
        assert_eq!(key(&left, &right, true), ["氏名"]);
    }

    #[test]
    fn columns_together_are_the_key_when_one_cannot_tell_records_apart() {
        // Two orders for each person, with the time they were written.
        let head = "社員番号,氏名,発令日,発令区分,部署コード,更新日時";
        let left = rows(head, 300, |i| {
            let (e, k) = (i / 3, i % 3);
            format!("E{e:04},氏名{e},202{k}-04-01,{},D{},2026-04-01 {i:06}", ["昇格", "異動"][(e + k) % 2], (e + k) % 7)
        });
        let right = changed(&left, |i, r| {
            r[5] = format!("2026-05-01 {i:06}");
            if i % 10 == 0 {
                r[4] = "D9".into();
            }
        });
        assert_eq!(key(&left, &right, true), ["社員番号", "発令日"]);
        // Payroll items: three columns.
        let left = rows("支給年月,社員番号,項目コード,金額", 400, |i| {
            format!("2026-0{},E{:03},P{},{}", 1 + i % 4, i / 16, i / 4 % 4, i * 7 % 50)
        });
        let right = changed(&left, |i, r| {
            if i % 9 == 0 {
                r[3] = "0".into();
            }
        });
        assert_eq!(key(&left, &right, true), ["支給年月", "社員番号", "項目コード"]);
    }

    #[test]
    fn a_number_repeated_by_mistake_is_not_a_part_of_a_longer_key() {
        let mut left = rows("コード,取引先名,区分", 100, |i| format!("C{i:03},取引先{},{}", i % 50, i % 3));
        left[60][0] = "C010".into();
        assert_eq!(key(&left, &left.clone(), true), Vec::<String>::new());
    }

    #[test]
    fn files_with_no_record_in_common() {
        let left = rows("氏名,社員番号,更新日時", 50, |i| format!("氏名{i},A{i},4-{i}"));
        let right = rows("氏名,社員番号,更新日時", 50, |i| format!("別名{i},B{i},5-{i}"));
        assert_eq!(key(&left, &right, true), ["社員番号"]);
        let cut = |t: &[Vec<String>]| t.iter().map(|r| vec![r[2].clone(), r[0].clone()]).collect::<Vec<_>>();
        assert_eq!(key(&cut(&left), &cut(&right), true), Vec::<String>::new());
        // The starts of large files may hold different records of the same ones.
        assert_eq!(key(&cut(&left), &cut(&right), false), ["氏名"]);
    }

    #[test]
    fn the_starts_of_large_files_in_different_orders() {
        // A tenth of the records of one start are in the other; every row number is.
        let body = |i: usize| format!("E{i:05},氏名{i},{},{}", i % 5, i % 11);
        let left = rows("No,社員番号,氏名,部署,等級", 1000, |i| format!("{},{}", i + 1, body(i)));
        let right = rows("No,社員番号,氏名,部署,等級", 1000, |i| format!("{},{}", i + 1, body(i * 10)));
        assert_eq!(key(&left, &right, false), ["社員番号"]);
    }

    #[test]
    fn files_that_cannot_have_a_key() {
        let one = rows("a,b", 0, |_| String::new());
        assert!(key(&one, &one, true).is_empty(), "no records");
        let twice = rows("a,a", 3, |i| format!("{i},{i}"));
        assert!(key(&twice, &twice, true).is_empty(), "two columns with one name");
        let (l, r) = (rows("a", 3, |i| i.to_string()), rows("b", 3, |i| i.to_string()));
        assert!(key(&l, &r, true).is_empty(), "no column in common");
    }

    #[test]
    fn very_many_columns_or_records_do_not_slow_the_guess() {
        let t0 = std::time::Instant::now();
        let head = (0..8000).map(|c| format!("c{c}")).collect::<Vec<_>>().join(",");
        let wide = rows(&head, 20, |i| (0..8000).map(|c| format!("{}", c + i)).collect::<Vec<_>>().join(","));
        assert_eq!(key(&wide, &wide, true), ["c0"]);
        let head = "aコード,bコード,cコード,d年,e月,f区分,g種別,h名,i名,j名,k年度,l年度";
        let long = rows(head, 30_000, |i| (1..13).map(|c| (i / c % 97).to_string()).collect::<Vec<_>>().join(","));
        key(&long, &long, true);
        assert!(t0.elapsed() < std::time::Duration::from_secs(20), "{:?}", t0.elapsed());
    }
}
