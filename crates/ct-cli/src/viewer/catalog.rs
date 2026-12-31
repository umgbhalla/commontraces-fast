//! What was on this machine last time, in one file: fixed records and arenas, read with one read and used as it is.
//! It is a start to check against the disk, never something to show unchecked. A file that is wrong in any way is
//! no catalog.
//!
//! All numbers are little-endian. After the header come, in this order: the records, newest first; where each row's
//! key starts, and where the last one ends; the hash and row of each name, by hash; the folders; the databases; the
//! keys; the texts.

use std::fs::File;
use std::io::Write;
use std::path::Path;
use std::sync::Arc;

use super::session::{Label, Title};
use crate::env::only_yours;

const MAGIC: &[u8; 8] = b"ctlist\0\x02";
const HEADER: usize = 64;
const RECORD: usize = 64;
const BY_HASH: usize = 12;
const DIR: usize = 40;
const DATABASE: usize = 64;

/// What tells one state of a file from another.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Stamp {
    pub dev: u64,
    pub ino: u64,
    /// In nanoseconds since 1970.
    pub mtime: i64,
    pub size: u64,
}

impl Stamp {
    #[must_use]
    pub fn of(at: &std::fs::Metadata) -> Stamp {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let mtime = at.mtime().saturating_mul(1_000_000_000).saturating_add(at.mtime_nsec());
            Stamp { dev: at.dev(), ino: at.ino(), mtime, size: at.len() }
        }
        #[cfg(not(unix))]
        Stamp { dev: 0, ino: 0, mtime: (crate::sqlite::mtime(at) * 1e9) as i64, size: at.len() }
    }
}

/// A folder that was looked in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Dir {
    pub path: Arc<str>,
    /// Which source it belongs to, and how far into that source's pattern it is.
    pub source: u8,
    pub part: u8,
    /// Its state before it was read, and when that was.
    pub dev: u64,
    pub mtime: i64,
    pub read: i64,
}

/// A database, and its state when its sessions were listed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Database {
    pub path: Arc<str>,
    pub source: u8,
    pub stamp: Stamp,
    pub wal: Option<(i64, u64)>,
}

/// One session, or a file too small to be one yet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    pub name: Arc<str>,
    pub source: u8,
    pub stamp: Stamp,
    /// It is in a database: its stamp has no file.
    pub in_database: bool,
    pub label: Label,
}

/// A catalog as it was read. Rows are looked up in place.
pub struct Catalog {
    bytes: Vec<u8>,
    rows: usize,
    dirs: usize,
    databases: usize,
    at: Places,
}

#[derive(Clone, Copy, Default)]
struct Places {
    starts: usize,
    hashes: usize,
    dirs: usize,
    databases: usize,
    keys: usize,
    texts: usize,
}

fn u32_at(b: &[u8], at: usize) -> u32 {
    b.get(at..at + 4).and_then(|b| b.try_into().ok()).map_or(0, u32::from_le_bytes)
}

fn u64_at(b: &[u8], at: usize) -> u64 {
    b.get(at..at + 8).and_then(|b| b.try_into().ok()).map_or(0, u64::from_le_bytes)
}

/// A hash to find damage and to look names up by, not to keep anyone out.
#[must_use]
pub fn hash(b: &[u8]) -> u64 {
    const K: u64 = 0x9E37_79B9_7F4A_7C15;
    let mix = |h: u64, n: u64| (h ^ n).wrapping_mul(K).rotate_left(29);
    let mut lanes = [K, K ^ 1, K ^ 2, K ^ 3];
    let (blocks, rest) = b.as_chunks::<32>();
    for block in blocks {
        for (i, lane) in lanes.iter_mut().enumerate() {
            *lane = mix(*lane, u64_at(block, i * 8));
        }
    }
    let mut h = lanes.into_iter().fold(b.len() as u64, mix);
    let (words, rest) = rest.as_chunks::<8>();
    for w in words {
        h = mix(h, u64::from_le_bytes(*w));
    }
    for c in rest {
        h = mix(h, u64::from(*c) + 1);
    }
    h ^ h >> 32
}

impl Default for Catalog {
    /// One with nothing in it.
    fn default() -> Self {
        Catalog { bytes: vec![0; 4], rows: 0, dirs: 0, databases: 0, at: Places::default() }
    }
}

impl Catalog {
    /// Read one. places is a hash of where sessions are looked for: a catalog of other places is no catalog.
    #[must_use]
    pub fn load(path: &Path, places: u64) -> Option<Catalog> {
        Self::of(std::fs::read(path).ok()?, places)
    }

    fn of(bytes: Vec<u8>, places: u64) -> Option<Catalog> {
        let len = bytes.len();
        let head = bytes.get(..HEADER)?;
        let count = |at| usize::try_from(u32_at(head, at)).ok();
        let (rows, dirs, databases) = (count(8)?, count(12)?, count(16)?);
        let keys_len = usize::try_from(u64_at(head, 24)).ok()?;
        let fits = head.starts_with(MAGIC) && u64_at(head, 32) == places && u64_at(head, 40) == len as u64;
        if !fits || u64_at(head, 56) != hash(&bytes[HEADER..]) ^ hash(&head[..56]) {
            return None;
        }
        let starts = HEADER + rows * RECORD;
        let hashes = starts + (rows + 1) * 4;
        let dirs_at = hashes + rows * BY_HASH;
        let databases_at = dirs_at + dirs * DIR;
        let keys = databases_at + databases * DATABASE;
        let texts = keys.checked_add(keys_len).filter(|t| *t <= len)?;
        let at = Places { starts, hashes, dirs: dirs_at, databases: databases_at, keys, texts };
        let c = Catalog { bytes, rows, dirs, databases, at };
        // every place in it is inside it, and every text is UTF-8
        let key_ok = |i: usize| c.key_start(i) <= c.key_start(i + 1);
        std::str::from_utf8(&c.bytes[keys..texts]).ok()?;
        let all = std::str::from_utf8(&c.bytes[texts..]).ok()?;
        let text_ok = |at: usize| {
            let (from, n) = (u32_at(&c.bytes, at) as usize, u32_at(&c.bytes, at + 4) as usize);
            all.get(from..from + n).is_some()
        };
        let ok = (0..rows).all(|i| {
            let r = HEADER + i * RECORD;
            key_ok(i) && [36, 44, 52].iter().all(|o| text_ok(r + o)) && c.row_by_hash(i).1 < rows
        }) && c.key_start(rows) == keys_len
            && (0..dirs).all(|i| text_ok(dirs_at + i * DIR + 28))
            && (0..databases).all(|i| text_ok(databases_at + i * DATABASE + 52));
        ok.then_some(c)
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.rows
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.rows == 0
    }

    fn text(&self, at: usize) -> &str {
        let from = self.at.texts + u32_at(&self.bytes, at) as usize;
        let b = self.bytes.get(from..from + u32_at(&self.bytes, at + 4) as usize);
        b.and_then(|b| std::str::from_utf8(b).ok()).unwrap_or_default()
    }

    fn key_start(&self, row: usize) -> usize {
        u32_at(&self.bytes, self.at.starts + row * 4) as usize
    }

    fn row_by_hash(&self, i: usize) -> (u64, usize) {
        let at = self.at.hashes + i * BY_HASH;
        (u64_at(&self.bytes, at), u32_at(&self.bytes, at + 8) as usize)
    }

    fn record(&self, row: usize) -> usize {
        HEADER + row * RECORD
    }

    #[must_use]
    pub fn mtime(&self, row: usize) -> i64 {
        u64_at(&self.bytes, self.record(row)) as i64
    }

    #[must_use]
    pub fn stamp(&self, row: usize) -> Stamp {
        let r = self.record(row);
        Stamp {
            mtime: self.mtime(row),
            size: u64_at(&self.bytes, r + 8),
            ino: u64_at(&self.bytes, r + 16),
            dev: u64_at(&self.bytes, r + 24),
        }
    }

    #[must_use]
    pub fn source(&self, row: usize) -> u8 {
        self.bytes[self.record(row) + 32]
    }

    #[must_use]
    pub fn in_database(&self, row: usize) -> bool {
        self.bytes[self.record(row) + 33] & 1 != 0
    }

    #[must_use]
    pub fn name(&self, row: usize) -> &str {
        self.text(self.record(row) + 36)
    }

    #[must_use]
    pub fn folder(&self, row: usize) -> &str {
        self.text(self.record(row) + 44)
    }

    #[must_use]
    pub fn title(&self, row: usize) -> Title {
        match self.bytes[self.record(row) + 34] {
            1 => Title::Text(self.text(self.record(row) + 52).to_owned()),
            2 => Title::Nothing,
            3 => Title::NotYet,
            _ => Title::Unread,
        }
    }

    #[must_use]
    pub fn is_unread(&self, row: usize) -> bool {
        self.bytes[self.record(row) + 34] == 0
    }

    #[must_use]
    pub fn label(&self, row: usize) -> Label {
        let folder = Some(self.folder(row)).filter(|f| !f.is_empty());
        Label { folder: folder.map(str::to_owned), title: self.title(row) }
    }

    /// Every row's key, each with a line end, for searching all of them at once.
    #[must_use]
    pub fn keys(&self) -> &[u8] {
        &self.bytes[self.at.keys..self.at.texts]
    }

    #[must_use]
    pub fn key(&self, row: usize) -> &[u8] {
        &self.keys()[self.key_start(row)..self.key_start(row + 1)]
    }

    /// The row whose key has this byte in it.
    #[must_use]
    pub fn row_at_key(&self, at: usize) -> usize {
        let (mut lo, mut hi) = (0, self.rows);
        while lo < hi {
            let mid = lo.midpoint(hi);
            if self.key_start(mid + 1) <= at { lo = mid + 1 } else { hi = mid }
        }
        lo
    }

    /// Where in keys a row starts.
    #[must_use]
    pub fn key_from(&self, row: usize) -> usize {
        self.key_start(row)
    }

    /// The row of a session.
    #[must_use]
    pub fn find(&self, name: &str) -> Option<usize> {
        let want = hash(name.as_bytes());
        let (mut lo, mut hi) = (0, self.rows);
        while lo < hi {
            let mid = lo.midpoint(hi);
            if self.row_by_hash(mid).0 < want { lo = mid + 1 } else { hi = mid }
        }
        (lo..self.rows)
            .map(|i| self.row_by_hash(i))
            .take_while(|r| r.0 == want)
            .map(|r| r.1)
            .find(|r| self.name(*r) == name)
    }

    #[must_use]
    pub fn row(&self, row: usize) -> Row {
        Row {
            name: self.name(row).into(),
            source: self.source(row),
            stamp: self.stamp(row),
            in_database: self.in_database(row),
            label: self.label(row),
        }
    }

    pub fn dirs(&self) -> impl Iterator<Item = Dir> + '_ {
        (0..self.dirs).map(|i| {
            let d = self.at.dirs + i * DIR;
            Dir {
                mtime: u64_at(&self.bytes, d) as i64,
                read: u64_at(&self.bytes, d + 8) as i64,
                dev: u64_at(&self.bytes, d + 16),
                source: self.bytes[d + 24],
                part: self.bytes[d + 25],
                path: self.text(d + 28).into(),
            }
        })
    }

    pub fn databases(&self) -> impl Iterator<Item = Database> + '_ {
        (0..self.databases).map(|i| {
            let d = self.at.databases + i * DATABASE;
            let n = |o| u64_at(&self.bytes, d + o);
            Database {
                stamp: Stamp { mtime: n(0) as i64, size: n(8), ino: n(16), dev: n(24) },
                wal: (self.bytes[d + 49] != 0).then(|| (n(32) as i64, n(40))),
                source: self.bytes[d + 48],
                path: self.text(d + 52).into(),
            }
        })
    }
}

/// What the filter looks in: the agent, the folder and the title in lower case, and a line end.
#[must_use]
pub fn key(harness: &str, home: &str, label: &Label) -> String {
    let title = if let Title::Text(t) = &label.title { t } else { "" };
    let folder = label.folder.as_deref().unwrap_or_default();
    let mut key = format!("{harness} {} {title}", short(home, folder)).to_lowercase().replace('\n', " ");
    key.push('\n');
    key
}

/// A folder with ~ for home.
#[must_use]
pub fn short<'a>(home: &str, folder: &'a str) -> std::borrow::Cow<'a, str> {
    match folder.strip_prefix(home) {
        Some(rest) if !home.is_empty() && (rest.is_empty() || rest.starts_with('/')) => format!("~{rest}").into(),
        _ => folder.into(),
    }
}

/// The bytes of a catalog. rows have to be newest first. None when it is more than one can hold.
#[must_use]
pub fn bytes(
    places: u64,
    home: &str,
    harness: impl Fn(u8) -> &'static str,
    rows: &[&Row],
    dirs: &[&Dir],
    databases: &[&Database],
) -> Option<Vec<u8>> {
    let mut texts = String::new();
    let mut text = |s: &str| {
        let at = (u32::try_from(texts.len()).ok()?, u32::try_from(s.len()).ok()?);
        texts.push_str(s);
        u32::try_from(texts.len()).ok()?;
        Some([at.0.to_le_bytes(), at.1.to_le_bytes()].concat())
    };
    let (mut keys, mut starts, mut hashes) = (String::new(), vec![], Vec::with_capacity(rows.len()));
    let mut out = vec![0; HEADER];
    for (i, r) in rows.iter().enumerate() {
        out.extend(r.stamp.mtime.to_le_bytes());
        for n in [r.stamp.size, r.stamp.ino, r.stamp.dev] {
            out.extend(n.to_le_bytes());
        }
        let (kind, title) = match &r.label.title {
            Title::Unread => (0, ""),
            Title::Text(t) => (1, t.as_str()),
            Title::Nothing => (2, ""),
            Title::NotYet => (3, ""),
        };
        out.extend([r.source, u8::from(r.in_database), kind, 0]);
        out.extend(text(&r.name)?);
        out.extend(text(r.label.folder.as_deref().unwrap_or_default())?);
        out.extend(text(title)?);
        out.extend([0; 4]);
        starts.extend(u32::try_from(keys.len()).ok()?.to_le_bytes());
        keys.push_str(&key(harness(r.source), home, &r.label));
        hashes.push((hash(r.name.as_bytes()), u32::try_from(i).ok()?));
    }
    starts.extend(u32::try_from(keys.len()).ok()?.to_le_bytes());
    out.extend(starts);
    hashes.sort_unstable();
    for (h, i) in hashes {
        out.extend(h.to_le_bytes());
        out.extend(i.to_le_bytes());
    }
    for d in dirs {
        out.extend(d.mtime.to_le_bytes());
        out.extend(d.read.to_le_bytes());
        out.extend(d.dev.to_le_bytes());
        out.extend([d.source, d.part, 0, 0]);
        out.extend(text(&d.path)?);
        out.extend([0; 4]);
    }
    for d in databases {
        out.extend(d.stamp.mtime.to_le_bytes());
        for n in [d.stamp.size, d.stamp.ino, d.stamp.dev] {
            out.extend(n.to_le_bytes());
        }
        let (mtime, size) = d.wal.unwrap_or_default();
        out.extend(mtime.to_le_bytes());
        out.extend(size.to_le_bytes());
        out.extend([d.source, u8::from(d.wal.is_some()), 0, 0]);
        out.extend(text(&d.path)?);
        out.extend([0; 4]);
    }
    out.extend(keys.as_bytes());
    out.extend(texts.as_bytes());
    out[..8].copy_from_slice(MAGIC);
    for (at, n) in [(8, rows.len()), (12, dirs.len()), (16, databases.len())] {
        out[at..at + 4].copy_from_slice(&u32::try_from(n).ok()?.to_le_bytes());
    }
    let len = out.len() as u64;
    for (at, n) in [(24, keys.len() as u64), (32, places), (40, len)] {
        out[at..at + 8].copy_from_slice(&n.to_le_bytes());
    }
    let sum = hash(&out[HEADER..]) ^ hash(&out[..56]);
    out[56..64].copy_from_slice(&sum.to_le_bytes());
    Some(out)
}

/// Put a catalog in the place of the one before it, in one step. The last to write wins.
pub fn save(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let beside = |end: &str| {
        let mut p = path.as_os_str().to_owned();
        p.push(end);
        std::path::PathBuf::from(p)
    };
    let private = |path: &Path| {
        let f = File::options().write(true).create(true).truncate(true).open(path)?;
        only_yours(path, 0o600);
        Ok::<_, std::io::Error>(f)
    };
    let lock = private(&beside(".lock"))?;
    lock.lock()?;
    let new = beside(".new");
    let mut f = private(&new)?;
    f.write_all(bytes)?;
    f.sync_all()?;
    std::fs::rename(&new, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn some_rows() -> Vec<Row> {
        let titles = [Title::Unread, Title::Text("Fix\nthe PARSER é".into()), Title::Nothing, Title::NotYet];
        (0..50_u64)
            .map(|i| Row {
                name: format!("/h/s{i}.jsonl").into(),
                source: (i % 3) as u8,
                stamp: Stamp { dev: i, ino: i * 7, mtime: 1000 - i as i64, size: 201 + i },
                in_database: i % 5 == 0,
                label: Label {
                    folder: (i % 2 == 0).then(|| format!("/h/p{i}")),
                    title: titles[i as usize % 4].clone(),
                },
            })
            .collect()
    }

    fn made() -> Vec<u8> {
        let rows = some_rows();
        let dir = Dir { path: "/h".into(), source: 1, part: 0, dev: 3, mtime: -4, read: 5 };
        let stamp = Stamp { dev: 1, ino: 2, mtime: 3, size: 4 };
        let db = Database { path: "/h/x.db".into(), source: 2, stamp, wal: Some((6, 7)) };
        bytes(9, "/h", |_| "codex", &rows.iter().collect::<Vec<_>>(), &[&dir], &[&db]).unwrap()
    }

    #[test]
    fn comes_back_as_it_was() {
        let c = Catalog::of(made(), 9).unwrap();
        let rows = some_rows();
        assert_eq!((0..c.len()).map(|i| c.row(i)).collect::<Vec<_>>(), rows);
        assert_eq!((c.dirs().count(), c.dirs().next().unwrap().mtime), (1, -4));
        assert_eq!(c.databases().next().unwrap().wal, Some((6, 7)));
        for (i, r) in rows.iter().enumerate() {
            assert_eq!(c.find(&r.name), Some(i));
            assert_eq!((c.row_at_key(c.key_from(i)), c.row_at_key(c.key_from(i + 1) - 1)), (i, i));
        }
        assert_eq!(c.find("/h/none"), None);
        assert_eq!(c.key(1), "codex  fix the parser é\n".as_bytes());
        assert_eq!(c.key(2), b"codex ~/p2 \n");
        assert!(Catalog::of(made(), 8).is_none(), "it is of other places");
    }

    /// Any byte that is wrong, and any part that is missing, makes it no catalog.
    #[test]
    fn damage_is_noticed() {
        let good = made();
        for i in 0..good.len() {
            let mut bad = good.clone();
            bad[i] ^= 1 << (i % 8);
            assert!(Catalog::of(bad, 9).is_none(), "byte {i}");
            assert!(Catalog::of(good[..i].to_vec(), 9).is_none(), "cut at {i}");
        }
        // a wrong place with a right sum
        for at in [HEADER + 36, HEADER + 40, HEADER + RECORD * 50 + 8, 24, 8, 12, 16] {
            let mut bad = good.clone();
            bad[at..at + 4].copy_from_slice(&0x7FFF_FFFF_u32.to_le_bytes());
            let sum = hash(&bad[HEADER..]) ^ hash(&bad[..56]);
            bad[56..64].copy_from_slice(&sum.to_le_bytes());
            assert!(Catalog::of(bad, 9).is_none(), "place {at}");
        }
    }

    #[test]
    fn saved_in_one_step() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("list");
        save(&path, &made()).unwrap();
        save(&path, &made()).unwrap();
        assert_eq!(Catalog::load(&path, 9).unwrap().len(), 50);
        assert!(!dir.path().join("list.new").exists());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        }
    }
}
