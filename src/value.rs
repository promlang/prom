//! Runtime values, answer schemas, and their JSON forms.

use serde_json::{Map, Value as Json, json};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;
use std::ops::Deref;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock, Weak};

pub(crate) mod count;
mod text;
pub(crate) use text::KeptString;
pub use text::{INLINE, TEXT_BYTES_AT, TEXT_DATA_AT, TEXT_SIZE_AT, Text};

/// A value of a prom program.
///
/// Values are immutable from the program's point of view, so the payloads of
/// text, lists, records and tables are shared (`Arc`) and cloning a value is cheap:
/// reading a variable, passing an input to a flow or taking an item of a list
/// never copies the data. A change, like `add x to list`, first copies a
/// payload that is shared (`Arc::make_mut`), so it is never visible through
/// another name. `Arc` rather than `Rc`, because the branches of `together`
/// read the values from before the block on other threads.
///
/// The layout is fixed (`repr(u8)`: a one-byte tag, then the payload) so
/// that code compiled by the native engine can read and write whole numbers,
/// numbers and yes/no in place (`src/runtime/native/jit.rs`, which checks the
/// layout before it relies on it).
#[derive(Clone, Debug)]
#[repr(u8)]
pub enum Value {
    Text(Text),
    Int(i64),
    Num(f64),
    Bool(bool),
    Missing,
    List(Arc<Payload<Vec<Value>>>),
    Record(Record),
    /// One answer of a choice, like `billing`.
    Choice(Text),
    /// A lookup table (`table of T`): text keys, hashed ([`Entries`]); its
    /// keys are shown sorted by Unicode code point (the byte order of
    /// UTF-8), so `keys(t)` and the JSON form are always in the same order.
    /// Never holds `missing`.
    Table(Arc<Payload<Entries>>),
}

/// The name of a field. Names written in programs (and the first few
/// names read from data) are made once by [`name`] and kept for the rest of
/// the process: copying one copies an address (no count of references to
/// change), and two of them are the same name when they are at the same
/// address. Other names read from data ([`data_name`]) are owned, counted
/// and freed with the last value that uses them, so data with ever new
/// names cannot grow the table of kept names without bound. Two names are
/// equal when their texts are, wherever they are kept.
pub struct Name {
    ptr: std::ptr::NonNull<u8>,
    /// The length in bytes, with [`OWNED`] set for an owned name (an
    /// `Arc<str>` given up to `ptr`). A `str` is never longer than
    /// `isize::MAX` bytes, so the top bit is free.
    len: usize,
}

/// The bit of [`Name::len`] set for an owned name.
const OWNED: usize = 1 << (usize::BITS - 1);

// A kept name is a `&'static str`, an owned one an `Arc<str>`: both can be
// shared between threads.
unsafe impl Send for Name {}
unsafe impl Sync for Name {}

impl Name {
    fn kept(s: &'static str) -> Name {
        Name {
            ptr: std::ptr::NonNull::from(s).cast(),
            len: s.len(),
        }
    }

    fn owned(s: &str) -> Name {
        let len = s.len();
        let raw = Arc::into_raw(Arc::<str>::from(s));
        Name {
            ptr: std::ptr::NonNull::new(raw as *mut u8).expect("an Arc is never null"),
            len: len | OWNED,
        }
    }

    #[inline]
    fn is_owned(&self) -> bool {
        self.len & OWNED != 0
    }

    #[inline]
    fn raw(&self) -> *const str {
        std::ptr::slice_from_raw_parts(self.ptr.as_ptr() as *const u8, self.len & !OWNED)
            as *const str
    }

    /// Whether `a` and `b` are the same name at the same address (two uses
    /// of a name made by [`name`], or two copies of one owned name). Names
    /// at different addresses can still be equal: see `==`.
    #[inline]
    pub fn ptr_eq(a: &Name, b: &Name) -> bool {
        a.ptr == b.ptr && a.len == b.len
    }

    #[inline]
    pub fn as_str(&self) -> &str {
        // Kept names live for the rest of the process; owned ones as long
        // as this `Name`, which holds a count of their `Arc`.
        unsafe { &*self.raw() }
    }

    /// One more holder of an owned name. Out of line: most names are kept,
    /// and copying or dropping one should stay a test of one bit.
    #[cold]
    #[inline(never)]
    fn count_up(&self) {
        // Made by `Arc::into_raw` in `Name::owned`.
        unsafe { Arc::increment_strong_count(self.raw()) }
    }

    /// One less holder of an owned name, freed with the last.
    #[cold]
    #[inline(never)]
    fn count_down(&self) {
        // Made by `Arc::into_raw` in `Name::owned`, counted by `count_up`.
        unsafe { Arc::decrement_strong_count(self.raw()) }
    }

    /// Whether this name is kept for the rest of the process (made by
    /// [`name`]), rather than owned.
    pub fn is_kept(&self) -> bool {
        !self.is_owned()
    }
}

impl Clone for Name {
    #[inline]
    fn clone(&self) -> Name {
        if self.is_owned() {
            self.count_up();
        }
        Name {
            ptr: self.ptr,
            len: self.len,
        }
    }
}

impl Drop for Name {
    #[inline]
    fn drop(&mut self) {
        if self.is_owned() {
            self.count_down();
        }
    }
}

impl Deref for Name {
    type Target = str;
    #[inline]
    fn deref(&self) -> &str {
        self.as_str()
    }
}

impl std::borrow::Borrow<str> for Name {
    fn borrow(&self) -> &str {
        self.as_str()
    }
}

impl PartialEq for Name {
    #[inline]
    fn eq(&self, other: &Name) -> bool {
        Name::ptr_eq(self, other) || self.as_str() == other.as_str()
    }
}

impl Eq for Name {}

impl std::hash::Hash for Name {
    fn hash<H: std::hash::Hasher>(&self, h: &mut H) {
        self.as_str().hash(h)
    }
}

impl PartialOrd for Name {
    fn partial_cmp(&self, other: &Name) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Name {
    fn cmp(&self, other: &Name) -> std::cmp::Ordering {
        self.as_str().cmp(other.as_str())
    }
}

impl fmt::Debug for Name {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        fmt::Debug::fmt(self.as_str(), f)
    }
}

impl fmt::Display for Name {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The entries of a table: a hash table from texts to values. The keys are
/// texts, so copying a table (to change a shared one) copies short keys in
/// place and shares long ones.
///
/// The order of the hash table is never shown. Wherever the language shows
/// an order (`keys`, JSON, printing, traces, the cache), [`Entries::iter`]
/// and the other ways through the entries give them sorted by key (Unicode
/// code point, the byte order of UTF-8), whatever the order they were added
/// in and whatever the seed of the hasher. Two tables are equal when they
/// hold the same entries.
///
/// Tables are read from untrusted JSON (`prom serve`), so the hasher is
/// keyed with secrets drawn at random ([`TableHasher`]): keys made to fall
/// in one bucket cannot be chosen without knowing them.
#[derive(Clone, Default)]
pub struct Entries {
    map: HashMap<Text, Value, TableHasher>,
}

/// The hasher of tables (see [`Entries`]): std's SipHash-1-3, keyed with
/// 128 random bits drawn from the system when the process (thread) first
/// makes a table, then changed for every new table. SipHash is a keyed
/// function made to resist hash flooding even from a client who sees how
/// long its requests take; faster hashers (foldhash: 12% faster on the
/// `names` kernel) disclaim that, and a server reading tables from requests
/// needs it.
pub type TableHasher = std::hash::RandomState;

/// The entries of a table, sorted by key.
pub type SortedEntries<'a> = std::vec::IntoIter<(&'a Text, &'a Value)>;

impl Entries {
    pub fn new() -> Entries {
        Entries::default()
    }

    pub fn with_capacity(n: usize) -> Entries {
        Entries {
            map: HashMap::with_capacity_and_hasher(n, TableHasher::default()),
        }
    }

    pub fn len(&self) -> usize {
        self.map.len()
    }

    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    pub fn get(&self, key: &str) -> Option<&Value> {
        self.map.get(key)
    }

    pub fn get_mut(&mut self, key: &str) -> Option<&mut Value> {
        self.map.get_mut(key)
    }

    pub fn contains_key(&self, key: &str) -> bool {
        self.map.contains_key(key)
    }

    /// Sets `key` to `value`, giving the value it had.
    pub fn insert(&mut self, key: Text, value: Value) -> Option<Value> {
        self.map.insert(key, value)
    }

    pub fn remove(&mut self, key: &str) -> Option<Value> {
        self.map.remove(key)
    }

    /// The entries sorted by key.
    pub fn iter(&self) -> SortedEntries<'_> {
        let mut all: Vec<(&Text, &Value)> = self.map.iter().collect();
        all.sort_unstable_by(|a, b| a.0.as_str().cmp(b.0.as_str()));
        all.into_iter()
    }

    /// The keys, sorted.
    pub fn keys(&self) -> impl Iterator<Item = &Text> {
        let mut keys: Vec<&Text> = self.map.keys().collect();
        keys.sort_unstable_by(|a, b| a.as_str().cmp(b.as_str()));
        keys.into_iter()
    }

    /// The values, in the order of their keys.
    pub fn values(&self) -> impl Iterator<Item = &Value> {
        self.iter().map(|(_, v)| v)
    }

    /// The values in no particular order, for work whose result does not
    /// depend on it (like checking that every value fits a type).
    pub fn values_unordered(&self) -> impl Iterator<Item = &Value> {
        self.map.values()
    }

    /// The entries sorted by key, taken out of the table.
    pub fn into_sorted(self) -> Vec<(Text, Value)> {
        let mut all: Vec<(Text, Value)> = self.map.into_iter().collect();
        all.sort_unstable_by(|a, b| a.0.as_str().cmp(b.0.as_str()));
        all
    }
}

impl PartialEq for Entries {
    fn eq(&self, other: &Entries) -> bool {
        self.map == other.map
    }
}

impl fmt::Debug for Entries {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.debug_map().entries(self.iter()).finish()
    }
}

impl FromIterator<(Text, Value)> for Entries {
    fn from_iter<I: IntoIterator<Item = (Text, Value)>>(iter: I) -> Entries {
        let iter = iter.into_iter();
        let mut e = Entries::with_capacity(iter.size_hint().0);
        e.extend(iter);
        e
    }
}

impl Extend<(Text, Value)> for Entries {
    fn extend<I: IntoIterator<Item = (Text, Value)>>(&mut self, iter: I) {
        self.map.extend(iter);
    }
}

impl<const N: usize> From<[(Text, Value); N]> for Entries {
    fn from(entries: [(Text, Value); N]) -> Entries {
        entries.into_iter().collect()
    }
}

/// Taken out of the table, the entries come sorted by key.
impl IntoIterator for Entries {
    type Item = (Text, Value);
    type IntoIter = std::vec::IntoIter<(Text, Value)>;
    fn into_iter(self) -> Self::IntoIter {
        self.into_sorted().into_iter()
    }
}

impl<'a> IntoIterator for &'a Entries {
    type Item = (&'a Text, &'a Value);
    type IntoIter = SortedEntries<'a>;
    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

/// The names kept for the rest of the process, and how many of them were
/// first read from data rather than written in a program.
struct Kept {
    names: HashSet<&'static str>,
    from_data: usize,
}

fn with_kept<R>(f: impl FnOnce(&mut Kept) -> R) -> R {
    use std::sync::Mutex;
    static KEPT: Mutex<Option<Kept>> = Mutex::new(None);
    let mut kept = KEPT.lock().unwrap_or_else(|e| e.into_inner());
    f(kept.get_or_insert_with(|| Kept {
        names: HashSet::new(),
        from_data: 0,
    }))
}

/// How many names first read from data [`data_name`] keeps for the rest of
/// the process, at most. Past that, new names from data are owned.
pub const DATA_NAMES_KEPT: usize = 1024;

/// The longest name read from data that [`data_name`] keeps, in bytes.
pub const DATA_NAME_KEPT_LEN: usize = 64;

/// The name `s`, kept for the rest of the process and shared with every
/// other use of the same name: for the field names written in programs
/// (their code, their types), so that looking a field up by name mostly
/// compares two addresses. A program has few names.
pub fn name(s: &str) -> Name {
    with_kept(|kept| {
        if let Some(n) = kept.names.get(s) {
            return Name::kept(n);
        }
        let n: &'static str = Box::leak(s.to_string().into_boxed_str());
        kept.names.insert(n);
        Name::kept(n)
    })
}

/// The name `s` read from data (a key of a JSON object, of a record read
/// back from the cache): the kept name when the program (or earlier data)
/// made it already; else kept while few names from data are
/// ([`DATA_NAMES_KEPT`], each at most [`DATA_NAME_KEPT_LEN`] bytes), and
/// owned past that. So a long-running `prom serve` reading JSON with ever
/// new keys keeps a bounded number of them.
pub fn data_name(s: &str) -> Name {
    with_kept(|kept| {
        if let Some(n) = kept.names.get(s) {
            return Name::kept(n);
        }
        if kept.from_data >= DATA_NAMES_KEPT || s.len() > DATA_NAME_KEPT_LEN {
            return Name::owned(s);
        }
        let n: &'static str = Box::leak(s.to_string().into_boxed_str());
        kept.names.insert(n);
        kept.from_data += 1;
        Name::kept(n)
    })
}

/// How many names are kept for the rest of the process.
pub fn kept_names() -> usize {
    with_kept(|kept| kept.names.len())
}

/// The fields of a record, kept in the order of their names (Unicode code
/// point order, the byte order of UTF-8, as JSON objects are written), as
/// a list being built or changed. A record has few fields, so a list
/// searched in order is faster to read, copy and drop than a tree. A
/// record value keeps its fields in a [`Record`]; both read as a
/// [`FieldSlice`].
#[derive(Clone, Default, PartialEq)]
pub struct Fields(Vec<(Name, Value)>);

impl Fields {
    pub fn new() -> Fields {
        Fields(Vec::new())
    }

    /// Sets field `k`, in its place.
    pub fn insert(&mut self, k: Name, v: Value) {
        if let Some((_, old)) = self.0.iter_mut().find(|(n, _)| Name::ptr_eq(n, &k)) {
            *old = v;
            return;
        }
        match self.0.binary_search_by(|(n, _)| (**n).cmp(&*k)) {
            Ok(i) => self.0[i].1 = v,
            Err(i) => self.0.insert(i, (k, v)),
        }
    }

    /// [`Fields::insert`], making the name only when the field is new.
    pub fn insert_str(&mut self, k: &str, v: Value) {
        match self.0.binary_search_by(|(n, _)| (**n).cmp(k)) {
            Ok(i) => self.0[i].1 = v,
            Err(i) => self.0.insert(i, (data_name(k), v)),
        }
    }
}

impl Deref for Fields {
    type Target = FieldSlice;
    #[inline]
    fn deref(&self) -> &FieldSlice {
        FieldSlice::of(&self.0)
    }
}

/// Fields in the order of their names, each name once: what a record
/// ([`Record`]) and a list of fields being built ([`Fields`]) read as.
#[repr(transparent)]
pub struct FieldSlice([(Name, Value)]);

impl FieldSlice {
    #[inline(always)]
    fn of(fields: &[(Name, Value)]) -> &FieldSlice {
        // SAFETY: `FieldSlice` is a transparent wrapper of the slice.
        unsafe { &*(fields as *const [(Name, Value)] as *const FieldSlice) }
    }

    pub fn get(&self, k: &str) -> Option<&Value> {
        self.0.iter().find(|(n, _)| same_name(n, k)).map(|(_, v)| v)
    }

    /// [`FieldSlice::get`], first by the address of the name.
    pub fn get_name(&self, k: &Name) -> Option<&Value> {
        match self.0.iter().find(|(n, _)| Name::ptr_eq(n, k)) {
            Some((_, v)) => Some(v),
            None => self.get(k),
        }
    }

    /// [`FieldSlice::get_name`], first at position `hint`, where the field
    /// was found last time; `hint` then remembers where it is found now.
    /// Records of one type keep their fields in one order, so a place in
    /// the program that reads a field of such records mostly looks at one
    /// position.
    #[inline]
    pub(crate) fn get_hinted(
        &self,
        k: &Name,
        hint: &std::sync::atomic::AtomicU32,
    ) -> Option<&Value> {
        use std::sync::atomic::Ordering::Relaxed;
        let at = hint.load(Relaxed) as usize;
        if let Some((n, v)) = self.0.get(at)
            && Name::ptr_eq(n, k)
        {
            return Some(v);
        }
        let at = match self.0.iter().position(|(n, _)| Name::ptr_eq(n, k)) {
            Some(i) => i,
            None => self.0.iter().position(|(n, _)| same_name(n, k))?,
        };
        hint.store(at as u32, Relaxed);
        Some(&self.0[at].1)
    }

    /// [`FieldSlice::get`], first at position `hint`, where the field was
    /// found last time; `hint` then remembers where it is found now.
    #[inline]
    fn get_at(&self, k: &str, hint: &std::sync::atomic::AtomicU32) -> Option<&Value> {
        use std::sync::atomic::Ordering::Relaxed;
        if let Some((n, v)) = self.0.get(hint.load(Relaxed) as usize)
            && same_name(n, k)
        {
            return Some(v);
        }
        let at = self.0.iter().position(|(n, _)| same_name(n, k))?;
        hint.store(at as u32, Relaxed);
        Some(&self.0[at].1)
    }

    /// The field `kind` (which option of a choice with fields a record
    /// is), found by the address of its name first.
    #[inline]
    pub(crate) fn kind(&self) -> Option<&Value> {
        self.get_name(name_kind_ref())
    }

    pub fn contains_key(&self, k: &str) -> bool {
        self.get(k).is_some()
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The fields in order of their names.
    pub fn iter(&self) -> impl Iterator<Item = (&Name, &Value)> {
        self.0.iter().map(|(n, v)| (n, v))
    }

    pub fn keys(&self) -> impl Iterator<Item = &Name> {
        self.0.iter().map(|(n, _)| n)
    }

    pub fn values(&self) -> impl Iterator<Item = &Value> {
        self.0.iter().map(|(_, v)| v)
    }

    /// A list of the same fields, to change.
    pub fn to_fields(&self) -> Fields {
        Fields(self.0.to_vec())
    }
}

impl PartialEq for FieldSlice {
    fn eq(&self, other: &FieldSlice) -> bool {
        self.0 == other.0
    }
}

/// The name `kind`, made once.
fn name_kind_ref() -> &'static Name {
    static KIND: OnceLock<Name> = OnceLock::new();
    KIND.get_or_init(|| name("kind"))
}

/// Whether two names are the same. Names are short: comparing their bytes
/// here is faster than calling `memcmp`.
fn same_name(a: &str, b: &str) -> bool {
    same_bytes(a.as_bytes(), b.as_bytes())
}

/// Whether two short strings of bytes are the same, without calling
/// `memcmp` for the short ones (names, keywords, single characters).
#[inline]
pub(crate) fn same_bytes(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len()
        && if a.len() <= 24 {
            a.iter().zip(b).all(|(x, y)| x == y)
        } else {
            a == b
        }
}

impl From<BTreeMap<String, Value>> for Fields {
    fn from(map: BTreeMap<String, Value>) -> Fields {
        Fields(map.into_iter().map(|(k, v)| (data_name(&k), v)).collect())
    }
}

impl FromIterator<(String, Value)> for Fields {
    fn from_iter<I: IntoIterator<Item = (String, Value)>>(iter: I) -> Fields {
        Fields::from(iter.into_iter().collect::<BTreeMap<_, _>>())
    }
}

impl std::ops::Index<&str> for FieldSlice {
    type Output = Value;
    fn index(&self, k: &str) -> &Value {
        self.get(k).expect("no field of that name")
    }
}

impl fmt::Debug for FieldSlice {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.debug_map().entries(self.iter()).finish()
    }
}

impl fmt::Debug for Fields {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        FieldSlice::fmt(self, f)
    }
}

/// The fields of a record value, in one block of memory: a count of the
/// values sharing them, the shape they were last found to have (as a
/// [`Payload`] keeps it), how many fields there are and room for, then the
/// fields themselves, in the order of their names. One allocation per
/// record (not one for the count and one for the list), and a field is
/// read one load closer to the value.
///
/// Like a payload, it is shared and copied on write: a change
/// ([`Record::insert`]) first copies fields another value shares, and
/// forgets the shape.
pub struct Record {
    ptr: std::ptr::NonNull<RecordHead>,
}

#[repr(C)]
struct RecordHead {
    count: std::sync::atomic::AtomicUsize,
    shape: AtomicU64,
    len: u32,
    cap: u32,
}

/// Where the fields start in the block of a [`Record`].
const RECORD_FIELDS: usize = std::mem::size_of::<RecordHead>();
const _: () = assert!(RECORD_FIELDS.is_multiple_of(std::mem::align_of::<(Name, Value)>()));

// The fields are values and names, which can be shared between threads; the
// count is atomic, as an `Arc`'s.
unsafe impl Send for Record {}
unsafe impl Sync for Record {}

impl Record {
    fn layout(cap: usize) -> std::alloc::Layout {
        let size = RECORD_FIELDS + cap * std::mem::size_of::<(Name, Value)>();
        let align = std::mem::align_of::<RecordHead>().max(std::mem::align_of::<(Name, Value)>());
        std::alloc::Layout::from_size_align(size, align).expect("a record of a sane size")
    }

    /// A record with no fields yet, and room for `cap`.
    pub(crate) fn with_capacity(cap: usize) -> Record {
        Record::in_block(blocks::take(cap), cap)
    }

    /// A record with no fields yet, and room for `cap`, in the block `at`
    /// (kept for `cap` fields), or in a new block when `at` is null.
    #[inline]
    fn in_block(at: *mut RecordHead, cap: usize) -> Record {
        let ptr = match std::ptr::NonNull::new(at) {
            Some(ptr) => ptr,
            None => {
                let layout = Record::layout(cap);
                // SAFETY: the layout is never of size zero (the head is in it).
                let raw = unsafe { std::alloc::alloc(layout) } as *mut RecordHead;
                let Some(ptr) = std::ptr::NonNull::new(raw) else {
                    std::alloc::handle_alloc_error(layout)
                };
                ptr
            }
        };
        let head = RecordHead {
            count: std::sync::atomic::AtomicUsize::new(1),
            shape: AtomicU64::new(0),
            len: 0,
            cap: u32::try_from(cap).expect("a record of fewer than 2^32 fields"),
        };
        // SAFETY: a block for `cap` fields that nothing uses: the head is
        // written.
        unsafe { ptr.as_ptr().write(head) };
        Record { ptr }
    }

    /// Fields already in the order of their names, each name once.
    pub(crate) fn from_sorted(fields: Vec<(Name, Value)>) -> Record {
        debug_assert!(fields.windows(2).all(|w| *w[0].0 < *w[1].0));
        let mut r = Record::with_capacity(fields.len());
        for (k, v) in fields {
            r.push_last(k, v);
        }
        r
    }

    #[inline(always)]
    fn head(&self) -> &RecordHead {
        // SAFETY: the block lives as long as any `Record` pointing at it.
        unsafe { self.ptr.as_ref() }
    }

    #[inline(always)]
    fn base(&self) -> *mut (Name, Value) {
        // SAFETY: the fields start right after the head, in the same block.
        unsafe { (self.ptr.as_ptr() as *mut u8).add(RECORD_FIELDS) as *mut (Name, Value) }
    }

    /// The fields, in the order of their names.
    #[inline(always)]
    pub fn as_slice(&self) -> &[(Name, Value)] {
        // SAFETY: the first `len` fields are written.
        unsafe { std::slice::from_raw_parts(self.base(), self.head().len as usize) }
    }

    /// Whether no other value shares these fields.
    #[inline]
    fn is_unique(&self) -> bool {
        self.head().count.load(Ordering::Acquire) == 1
    }

    /// Adds field `k` after the others, in a record no other value
    /// shares; `k` must come after every name already there.
    #[inline]
    pub(crate) fn push_last(&mut self, k: Name, v: Value) {
        debug_assert!(self.is_unique());
        debug_assert!(self.as_slice().last().is_none_or(|(n, _)| **n < *k));
        let (len, cap) = (self.head().len, self.head().cap);
        if len == cap {
            self.grow(1);
        }
        // SAFETY: there is room for field number `len`, and no other value
        // reads this record.
        unsafe {
            self.base().add(len as usize).write((k, v));
            (*self.ptr.as_ptr()).len = len + 1;
        }
    }

    /// The room for this record's fields, to write them in place, in the
    /// order of their names, from the first, in a record no other value
    /// shares, with no fields yet: how many were written is given to
    /// [`Record::set_len`] after. Until then the record has none (a
    /// field written and not counted is never dropped).
    #[inline(always)]
    pub(crate) fn room(&mut self) -> *mut (Name, Value) {
        debug_assert!(self.is_unique() && self.head().len == 0);
        self.base()
    }

    /// Counts the first `len` fields written in [`Record::room`].
    ///
    /// # Safety
    ///
    /// The first `len` fields, `len` at most the record's room, were
    /// written there, each name once, in the order of the names.
    #[inline(always)]
    pub(crate) unsafe fn set_len(&mut self, len: usize) {
        debug_assert!(len <= self.head().cap as usize);
        // SAFETY: the record is not shared; its first `len` fields are
        // written.
        unsafe { (*self.ptr.as_ptr()).len = len as u32 };
        debug_assert!(self.as_slice().windows(2).all(|w| *w[0].0 < *w[1].0));
    }

    /// Room for `more` fields more, in a record no other value shares.
    #[cold]
    fn grow(&mut self, more: usize) {
        let (len, cap) = (self.head().len as usize, self.head().cap as usize);
        let want = (len + more).max(cap * 2).max(4);
        let new = Record::layout(want);
        // SAFETY: the block was allocated with the layout of `cap` fields;
        // fields are moved as bytes, which is what moving them is.
        let raw = unsafe {
            std::alloc::realloc(
                self.ptr.as_ptr() as *mut u8,
                Record::layout(cap),
                new.size(),
            )
        } as *mut RecordHead;
        let Some(ptr) = std::ptr::NonNull::new(raw) else {
            std::alloc::handle_alloc_error(new)
        };
        self.ptr = ptr;
        // SAFETY: the record is not shared, so the head can be written.
        unsafe {
            (*ptr.as_ptr()).cap = u32::try_from(want).expect("a record of fewer than 2^32 fields")
        };
    }

    /// The fields, to change: copied first when another value shares them,
    /// with room for `more` fields more. The shape is forgotten.
    fn make_mut(&mut self, more: usize) {
        if !self.is_unique() {
            let mut copy = Record::with_capacity(self.head().len as usize + more);
            for (k, v) in self.as_slice() {
                copy.push_last(k.clone(), v.clone());
            }
            *self = copy;
        }
        // SAFETY: the record is not shared now.
        unsafe { *(*self.ptr.as_ptr()).shape.get_mut() = 0 };
    }

    /// Sets field `k`, in its place: copies the fields first if another
    /// value shares them, and forgets the shape.
    pub fn insert(&mut self, k: Name, v: Value) {
        self.make_mut(1);
        let len = self.head().len as usize;
        // SAFETY: not shared (`make_mut`), so the fields can be changed.
        let fields = unsafe { std::slice::from_raw_parts_mut(self.base(), len) };
        if let Some((_, old)) = fields.iter_mut().find(|(n, _)| Name::ptr_eq(n, &k)) {
            *old = v;
            return;
        }
        match fields.binary_search_by(|(n, _)| (**n).cmp(&*k)) {
            Ok(i) => fields[i].1 = v,
            Err(i) => {
                if self.head().len == self.head().cap {
                    self.grow(1);
                }
                // SAFETY: there is room for one more field; the fields from
                // `i` on move up one place, as bytes, and `i` is written.
                unsafe {
                    let at = self.base().add(i);
                    std::ptr::copy(at, at.add(1), len - i);
                    at.write((k, v));
                    (*self.ptr.as_ptr()).len = (len + 1) as u32;
                }
            }
        }
    }

    pub(crate) fn has_shape(&self, key: u64) -> bool {
        self.head().shape.load(Ordering::Relaxed) == key
    }

    /// A record whose `cap` fields (at most 64) are written in any order:
    /// see [`RecordBuilder`].
    pub(crate) fn builder(cap: usize) -> RecordBuilder {
        assert!(
            cap <= 64,
            "a record built in any order has at most 64 fields"
        );
        RecordBuilder {
            rec: Record::with_capacity(cap),
            cap,
            written: 0,
        }
    }

    /// Whether two records share their fields (as `Arc::ptr_eq`).
    pub fn ptr_eq(a: &Record, b: &Record) -> bool {
        a.ptr == b.ptr
    }

    /// The address of the fields: the same for records that share them.
    pub(crate) fn addr(&self) -> usize {
        self.ptr.as_ptr() as usize
    }

    /// Remembers that the record has the shape `key` (see
    /// [`Payload::set_shape`]).
    pub(crate) fn set_shape(&self, key: u64) {
        self.head().shape.store(key, Ordering::Relaxed);
    }

    fn shape_cell(&self) -> &AtomicU64 {
        &self.head().shape
    }
}

impl Clone for Record {
    #[inline]
    fn clone(&self) -> Record {
        // As `Arc::clone`: a count past `isize::MAX` aborts.
        let old = self.head().count.fetch_add(1, Ordering::Relaxed);
        if old > isize::MAX as usize {
            std::process::abort();
        }
        Record { ptr: self.ptr }
    }
}

impl Drop for Record {
    #[inline]
    fn drop(&mut self) {
        // The only holder frees the block at once: no other value can
        // count itself in meanwhile, as none holds the record (the load
        // acquires what earlier holders released).
        if self.head().count.load(Ordering::Acquire) == 1 {
            self.free();
            return;
        }
        // As `Arc`'s drop: the last holder frees the block.
        if self.head().count.fetch_sub(1, Ordering::Release) != 1 {
            return;
        }
        std::sync::atomic::fence(Ordering::Acquire);
        self.free();
    }
}

impl Record {
    #[inline(never)]
    fn free(&mut self) {
        blocks::with(|kept| self.free_in(kept));
    }

    /// [`Record::free`], its block given to `kept`, this thread's kept
    /// blocks found already, when they take it.
    #[inline]
    fn free_in(&mut self, kept: Option<&blocks::Kept>) {
        let (len, cap) = (self.head().len as usize, self.head().cap as usize);
        // SAFETY: the last holder: nothing reads the block any more. Each
        // field is dropped once; a value that frees nothing is not (most
        // fields are numbers, yes/no and short texts).
        unsafe {
            let fields = self.base();
            for i in 0..len {
                let (n, v) = &mut *fields.add(i);
                std::ptr::drop_in_place(n);
                if !v.is_plain() {
                    drop_in(std::ptr::read(v), kept);
                }
            }
            if !kept.is_some_and(|k| blocks::give_in(k, cap, self.ptr.as_ptr())) {
                std::alloc::dealloc(self.ptr.as_ptr() as *mut u8, Record::layout(cap));
            }
        }
    }
}

/// Drops `v`, this thread's kept blocks found already (`kept`): a record
/// or a list held only here is let go of with the records in it, each
/// record's block given to `kept` (one search for this thread's blocks
/// for a whole tree, not one for each record).
fn drop_in(v: Value, kept: Option<&blocks::Kept>) {
    match v {
        Value::Record(r) if r.is_unique() => {
            let mut r = std::mem::ManuallyDrop::new(r);
            r.free_in(kept);
        }
        Value::List(a) => {
            if let Ok(items) = Arc::try_unwrap(a) {
                for item in items.into_inner() {
                    if !item.is_plain() {
                        drop_in(item, kept);
                    }
                }
            }
        }
        v => drop(v),
    }
}

/// Blocks of records let go of, kept for the next records of the same
/// size on the same thread: a program makes and drops many small records,
/// and taking a block from here is much cheaper than from the allocator.
///
/// Each thread keeps blocks of records of up to [`blocks::SIZES`] fields,
/// at most [`blocks::KEEP_BYTES`] of them in all (enough for the tokens of
/// a file the lexer gave as `Value`s, let go before the next file's are
/// made: spec/typed.md §6.40, §6.47). A block is any block of that size:
/// one made on another thread is kept by the thread that lets it go.
///
/// Blocks are also passed between threads through a pool (`STASH`), of
/// at most [`blocks::STASH_BYTES`], a list for each size (spec/typed.md
/// §6.49): a thread that ends leaves what it kept there, and so does,
/// past [`blocks::HAND_BYTES`], a thread that lets go of records but never
/// took any from the pool (the caller of the typed engines, dropping what
/// each run gave: each run is a thread of its own, which takes the blocks
/// of the size it runs out of there). What the pool has no room for goes
/// back to the allocator.
mod blocks {
    use super::{Record, RecordHead};
    use std::cell::Cell;
    use std::ptr::null_mut;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};

    /// The largest record, in fields, whose block is kept.
    pub(super) const SIZES: usize = 12;
    /// How many bytes of blocks a thread keeps at most, of all sizes.
    pub(super) const KEEP_BYTES: usize = 8 << 20;
    /// How many bytes of blocks the pool holds at most, of all sizes.
    pub(super) const STASH_BYTES: usize = KEEP_BYTES;
    /// How many bytes of blocks a thread that lets go of records, and has
    /// taken none from the pool, keeps before it leaves them there.
    pub(super) const HAND_BYTES: usize = 1 << 20;
    /// How many times a thread takes blocks from the pool at most.
    const TAKES: u8 = 64;

    /// The bytes of a block for `cap` fields.
    #[inline(always)]
    fn bytes(cap: usize) -> usize {
        super::RECORD_FIELDS + cap * std::mem::size_of::<(super::Name, super::Value)>()
    }

    /// Lists of blocks, one for each size, linked through their first
    /// word, their last blocks, how many each has, and their bytes.
    struct Lists {
        first: [*mut RecordHead; SIZES + 1],
        last: [*mut RecordHead; SIZES + 1],
        count: [usize; SIZES + 1],
        bytes: usize,
    }

    // SAFETY: blocks nothing uses, owned by the lists alone.
    unsafe impl Send for Lists {}

    impl Lists {
        const EMPTY: Lists = Lists {
            first: [null_mut(); SIZES + 1],
            last: [null_mut(); SIZES + 1],
            count: [0; SIZES + 1],
            bytes: 0,
        };

        /// Gives every block back to the allocator.
        fn free(self) {
            for (cap, mut at) in self.first.into_iter().enumerate() {
                while !at.is_null() {
                    // SAFETY: a kept block: its first word links the next,
                    // and it was allocated for `cap` fields.
                    unsafe {
                        let next = *(at as *mut *mut RecordHead);
                        std::alloc::dealloc(at as *mut u8, Record::layout(cap));
                        at = next;
                    }
                }
            }
        }

        /// Moves the list of blocks for `cap` fields of `from` before this
        /// one's.
        fn take_list(&mut self, from: &mut Lists, cap: usize) {
            let (theirs, last) = (from.first[cap], from.last[cap]);
            if theirs.is_null() {
                return;
            }
            // SAFETY: `last` is their last block, linked to none.
            unsafe { *(last as *mut *mut RecordHead) = self.first[cap] };
            if self.first[cap].is_null() {
                self.last[cap] = last;
            }
            self.first[cap] = theirs;
            let n = std::mem::take(&mut from.count[cap]);
            self.count[cap] += n;
            self.bytes += n * bytes(cap);
            from.bytes -= n * bytes(cap);
            from.first[cap] = null_mut();
            from.last[cap] = null_mut();
        }
    }

    /// The pool: blocks threads left, for the threads that run out of
    /// blocks of a size.
    static STASH: Mutex<Lists> = Mutex::new(Lists::EMPTY);
    /// The bytes the pool holds, and a bit for each size it has blocks of:
    /// read without its lock (written with it held).
    static STASH_HELD: AtomicUsize = AtomicUsize::new(0);
    static STASH_SIZES: AtomicU32 = AtomicU32::new(0);

    /// Writes down what `stash` holds in [`STASH_HELD`] and
    /// [`STASH_SIZES`].
    fn note(stash: &Lists) {
        STASH_HELD.store(stash.bytes, Ordering::Relaxed);
        let sizes = (0..=SIZES)
            .filter(|&cap| !stash.first[cap].is_null())
            .fold(0, |m, cap| m | 1 << cap);
        STASH_SIZES.store(sizes, Ordering::Relaxed);
    }

    /// Leaves in the pool what of `lists` it has room for, the list of
    /// each size whole or not at all; what is left is given back.
    fn stash(mut lists: Lists) -> Lists {
        if lists.bytes == 0 {
            return lists;
        }
        let Ok(mut stash) = STASH.lock() else {
            return lists;
        };
        for cap in 0..=SIZES {
            if stash.bytes + lists.count[cap] * bytes(cap) <= STASH_BYTES {
                stash.take_list(&mut lists, cap);
            }
        }
        note(&stash);
        lists
    }

    /// The blocks a thread keeps.
    pub(super) struct Kept {
        first: [Cell<*mut RecordHead>; SIZES + 1],
        /// The last block of each list (null when it is empty).
        last: [Cell<*mut RecordHead>; SIZES + 1],
        /// How many blocks each list has.
        count: [Cell<usize>; SIZES + 1],
        /// The bytes of all the blocks kept.
        bytes: Cell<usize>,
        /// How many times this thread took blocks from the pool (at most
        /// [`TAKES`]).
        took: Cell<u8>,
        /// Whether this thread runs programs ([`makes_records`]): it keeps
        /// what it lets go of, and never hands it over.
        maker: Cell<bool>,
    }

    impl Drop for Kept {
        fn drop(&mut self) {
            stash(self.lists()).free();
        }
    }

    impl Kept {
        /// Every block of this thread, taken out of it.
        fn lists(&self) -> Lists {
            Lists {
                first: std::array::from_fn(|cap| self.first[cap].replace(null_mut())),
                last: std::array::from_fn(|cap| self.last[cap].replace(null_mut())),
                count: std::array::from_fn(|cap| self.count[cap].replace(0)),
                bytes: self.bytes.replace(0),
            }
        }

        /// Adds the blocks of `lists` to this thread's.
        fn take_lists(&self, mut lists: Lists) {
            let mut mine = self.lists();
            for cap in 0..=SIZES {
                mine.take_list(&mut lists, cap);
            }
            for cap in 0..=SIZES {
                self.first[cap].set(mine.first[cap]);
                self.last[cap].set(mine.last[cap]);
                self.count[cap].set(mine.count[cap]);
            }
            self.bytes.set(mine.bytes);
        }

        /// Leaves this thread's blocks in the pool, what it has room for:
        /// for a thread that lets go of records other threads made (the
        /// caller of the typed engines, dropping what each run gave), so
        /// that the threads that make records take them there, not from
        /// the allocator, while this thread would give them back to it.
        #[cold]
        #[inline(never)]
        fn hand_over(&self) {
            self.take_lists(stash(self.lists()));
        }

        /// Takes the pool's blocks for `cap` fields, when this thread has
        /// none left (at most [`TAKES`] times): whether it took some.
        #[cold]
        #[inline(never)]
        fn take_stashed(&self, cap: usize) -> bool {
            if self.took.get() >= TAKES || STASH_SIZES.load(Ordering::Relaxed) & 1 << cap == 0 {
                return false;
            }
            self.took.set(self.took.get() + 1);
            let Ok(mut stash) = STASH.lock() else {
                return false;
            };
            let mut mine = Lists::EMPTY;
            mine.take_list(&mut stash, cap);
            note(&stash);
            drop(stash);
            if mine.bytes == 0 {
                return false;
            }
            self.take_lists(mine);
            true
        }
    }

    thread_local! {
        static KEPT: Kept = const {
            Kept {
                first: [const { Cell::new(null_mut()) }; SIZES + 1],
                last: [const { Cell::new(null_mut()) }; SIZES + 1],
                count: [const { Cell::new(0) }; SIZES + 1],
                bytes: Cell::new(0),
                took: Cell::new(0),
                maker: Cell::new(false),
            }
        };
    }

    /// A block kept for `cap` fields, or null.
    #[inline]
    pub(super) fn take(cap: usize) -> *mut RecordHead {
        if cap > SIZES {
            return null_mut();
        }
        KEPT.try_with(|k| take_in(k, cap)).unwrap_or(null_mut())
    }

    /// [`take`] from this thread's blocks `k`, found already.
    #[inline]
    pub(super) fn take_in(k: &Kept, cap: usize) -> *mut RecordHead {
        if cap > SIZES {
            return null_mut();
        }
        let mut at = k.first[cap].get();
        if at.is_null() {
            if !k.take_stashed(cap) {
                return at;
            }
            at = k.first[cap].get();
            if at.is_null() {
                return at;
            }
        }
        // SAFETY: a kept block links the next one in its first word.
        let next = unsafe { *(at as *mut *mut RecordHead) };
        k.first[cap].set(next);
        if next.is_null() {
            k.last[cap].set(null_mut());
        }
        k.count[cap].set(k.count[cap].get() - 1);
        k.bytes.set(k.bytes.get() - bytes(cap));
        at
    }

    /// [`give`] to this thread's blocks `k`, found already: keeps the
    /// block `at`, for `cap` fields, that nothing uses any more; `false`
    /// when it is not kept (the caller frees it).
    #[inline]
    pub(super) fn give_in(k: &Kept, cap: usize, at: *mut RecordHead) -> bool {
        if cap > SIZES {
            return false;
        }
        let mut n = k.bytes.get() + bytes(cap);
        if n > HAND_BYTES
            && !k.maker.get()
            && k.took.get() == 0
            && STASH_HELD.load(Ordering::Relaxed) + k.bytes.get() <= STASH_BYTES
        {
            k.hand_over();
            n = k.bytes.get() + bytes(cap);
        }
        if n > KEEP_BYTES {
            return false;
        }
        // SAFETY: the block is not used: its first word links the list.
        unsafe { *(at as *mut *mut RecordHead) = k.first[cap].get() };
        if k.first[cap].get().is_null() {
            k.last[cap].set(at);
        }
        k.first[cap].set(at);
        k.count[cap].set(k.count[cap].get() + 1);
        k.bytes.set(n);
        true
    }

    /// Marks this thread as one that runs programs, which make records as
    /// well as let go of them: it keeps the blocks it lets go of for
    /// itself.
    pub(super) fn makes_records() {
        let _ = KEPT.try_with(|k| k.maker.set(true));
    }

    /// Runs `f` with this thread's blocks, found once for all the records
    /// it makes or lets go of (on some platforms finding them is a call,
    /// which costs as much as taking a block): `None` while the thread
    /// ends.
    #[inline]
    pub(super) fn with<R>(f: impl FnOnce(Option<&Kept>) -> R) -> R {
        let mut f = Some(f);
        match KEPT.try_with(|k| (f.take().expect("called once"))(Some(k))) {
            Ok(r) => r,
            Err(_) => (f.take().expect("not called yet"))(None),
        }
    }
}

/// Marks this thread as one that runs programs (the thread of a run of
/// the engines): the blocks of records it lets go of are kept for the
/// records it makes, never left to other threads.
pub(crate) fn makes_records() {
    blocks::makes_records();
}

/// Drops `v`; when it is a list nothing else holds, its records are let go
/// of many at a time ([`Records::drop_value`]).
pub(crate) fn drop_all(v: Value) {
    if let Value::List(a) = v
        && let Ok(items) = Arc::try_unwrap(a)
    {
        let items = items.into_inner();
        Records::with(|rs| {
            for item in items {
                rs.drop_value(item);
            }
        });
    }
}

/// Records made, or let go of, many at a time ([`Records::with`]): this
/// thread's kept blocks of records are found once for all of them
/// (spec/typed.md §6.47).
pub(crate) struct Records<'a> {
    kept: Option<&'a blocks::Kept>,
}

impl Records<'_> {
    /// Runs `f` with this thread's kept blocks of records found.
    #[inline]
    pub(crate) fn with<R>(f: impl FnOnce(&mut Records<'_>) -> R) -> R {
        blocks::with(|kept| f(&mut Records { kept }))
    }

    /// [`Record::with_capacity`], its block taken from the blocks found.
    #[inline]
    pub(crate) fn record(&mut self, cap: usize) -> Record {
        let at = match self.kept {
            Some(k) => blocks::take_in(k, cap),
            None => std::ptr::null_mut(),
        };
        Record::in_block(at, cap)
    }

    /// Drops `v`. A record nothing else holds is freed here, its block
    /// given to the blocks found.
    #[inline]
    pub(crate) fn drop_value(&mut self, v: Value) {
        match v {
            Value::Record(r) if r.is_unique() => {
                let mut r = std::mem::ManuallyDrop::new(r);
                r.free_in(self.kept);
            }
            v => drop(v),
        }
    }
}

/// A record being made, its fields written in any order (each straight to
/// its place, in the order of their names), then [`RecordBuilder::finish`]ed
/// once every one is. Dropped before that, it drops the fields written.
pub(crate) struct RecordBuilder {
    /// The record, of length 0 until finished.
    rec: Record,
    cap: usize,
    /// Which fields are written, one bit each.
    written: u64,
}

impl RecordBuilder {
    /// Writes field number `j` (counted in the order of the names): name
    /// `k`, value `v`. Each field is written once.
    #[inline]
    pub(crate) fn put_at(&mut self, j: usize, k: Name, v: Value) {
        assert!(
            j < self.cap && self.written & (1 << j) == 0,
            "a field written once"
        );
        // SAFETY: room for `cap` fields; field `j` is not written yet.
        unsafe { self.rec.base().add(j).write((k, v)) };
        self.written |= 1 << j;
    }

    /// The record, every field written.
    #[inline]
    pub(crate) fn finish(self) -> Record {
        let all = if self.cap == 64 {
            u64::MAX
        } else {
            (1u64 << self.cap) - 1
        };
        assert_eq!(self.written, all, "every field written");
        let me = std::mem::ManuallyDrop::new(self);
        // SAFETY: the record is moved out of the builder, which is never
        // dropped; every field is written and the record not shared yet.
        unsafe {
            let rec = std::ptr::read(&me.rec);
            (*rec.ptr.as_ptr()).len = me.cap as u32;
            rec
        }
    }
}

impl Drop for RecordBuilder {
    fn drop(&mut self) {
        for j in 0..self.cap {
            if self.written & (1 << j) != 0 {
                // SAFETY: field `j` is written, and dropped once.
                unsafe { std::ptr::drop_in_place(self.rec.base().add(j)) };
            }
        }
    }
}

impl Deref for Record {
    type Target = FieldSlice;
    #[inline(always)]
    fn deref(&self) -> &FieldSlice {
        FieldSlice::of(self.as_slice())
    }
}

impl PartialEq for Record {
    fn eq(&self, other: &Record) -> bool {
        self.as_slice() == other.as_slice()
    }
}

impl fmt::Debug for Record {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        FieldSlice::fmt(self, f)
    }
}

/// The items of a list, or the fields of a record or a table, with the
/// shape they were last found to have (see [`Schema::conform`]), so that a
/// value given to flows again and again (a long list of records passed down
/// a recursive flow, a new record around it, the same record to many
/// flows) is checked against a type once, not at every `run`.
///
/// It reads as the items or fields themselves. Every change goes through
/// `DerefMut` (`Arc::make_mut`, which copies a payload another name
/// shares), and forgets the shape, as does a copy; so a payload keeps a
/// shape only while it is unchanged, and a shared payload never changes.
pub struct Payload<T> {
    data: T,
    /// The key of the shape (see `Schema::key`), or 0 for none.
    shape: AtomicU64,
}

impl<T> Payload<T> {
    pub fn new(data: T) -> Payload<T> {
        Payload {
            data,
            shape: AtomicU64::new(0),
        }
    }

    pub fn into_inner(self) -> T {
        self.data
    }

    pub(crate) fn has_shape(&self, key: u64) -> bool {
        self.shape.load(Ordering::Relaxed) == key
    }

    /// Remembers that the payload has the shape `key`. A payload never
    /// changes while it is shared, so whoever finds it to have a shape is
    /// right for as long as it is shared.
    pub(crate) fn set_shape(&self, key: u64) {
        self.shape.store(key, Ordering::Relaxed);
    }
}

impl<T> Deref for Payload<T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.data
    }
}

impl<T> std::ops::DerefMut for Payload<T> {
    fn deref_mut(&mut self) -> &mut T {
        *self.shape.get_mut() = 0;
        &mut self.data
    }
}

impl<T: Clone> Clone for Payload<T> {
    fn clone(&self) -> Payload<T> {
        Payload::new(self.data.clone())
    }
}

impl<T: PartialEq> PartialEq for Payload<T> {
    fn eq(&self, other: &Payload<T>) -> bool {
        self.data == other.data
    }
}

impl<T: fmt::Debug> fmt::Debug for Payload<T> {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        self.data.fmt(f)
    }
}

impl Value {
    pub fn text(s: impl Into<Text>) -> Value {
        Value::Text(s.into())
    }

    pub fn list(items: Vec<Value>) -> Value {
        Value::List(Arc::new(Payload::new(items)))
    }

    pub fn record(fields: BTreeMap<String, Value>) -> Value {
        Value::from_fields(Fields::from(fields))
    }

    pub fn from_fields(fields: Fields) -> Value {
        Value::Record(Record::from_sorted(fields.0))
    }

    /// A record made of fields already in the order of their names, each
    /// name once.
    pub(crate) fn sorted_record(fields: Vec<(Name, Value)>) -> Value {
        Value::Record(Record::from_sorted(fields))
    }

    pub fn table(entries: BTreeMap<String, Value>) -> Value {
        Value::table_of(
            entries
                .into_iter()
                .map(|(k, v)| (Text::from(k), v))
                .collect(),
        )
    }

    pub fn table_of(entries: Entries) -> Value {
        Value::Table(Arc::new(Payload::new(entries)))
    }

    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Value::Int(n) => Some(*n as f64),
            Value::Num(n) => Some(*n),
            _ => None,
        }
    }

    pub fn kind(&self) -> &'static str {
        match self {
            Value::Text(_) => "text",
            Value::Int(_) => "integer",
            Value::Num(_) => "number",
            Value::Bool(_) => "yes/no",
            Value::Missing => "missing",
            Value::List(_) => "list",
            Value::Record(_) => "record",
            Value::Choice(_) => "answer",
            Value::Table(_) => "table",
        }
    }

    pub fn to_json(&self) -> Json {
        match self {
            Value::Text(s) | Value::Choice(s) => Json::String(s.to_string()),
            Value::Int(n) => json!(n),
            Value::Num(n) => json!(n),
            Value::Bool(b) => Json::Bool(*b),
            Value::Missing => Json::Null,
            Value::List(items) => Json::Array(items.iter().map(Value::to_json).collect()),
            Value::Record(fields) => Json::Object(
                fields
                    .iter()
                    .map(|(k, v)| (k.to_string(), v.to_json()))
                    .collect(),
            ),
            Value::Table(entries) => Json::Object(
                entries
                    .iter()
                    .map(|(k, v)| (k.to_string(), v.to_json()))
                    .collect(),
            ),
        }
    }

    /// Untyped conversion, used for `--input` before a schema is applied.
    pub fn from_json(j: &Json) -> Value {
        match j {
            Json::Null => Value::Missing,
            Json::Bool(b) => Value::Bool(*b),
            Json::Number(n) => n
                .as_i64()
                .map(Value::Int)
                .unwrap_or_else(|| Value::Num(n.as_f64().unwrap_or(0.0))),
            Json::String(s) => Value::text(s.as_str()),
            Json::Array(a) => Value::list(a.iter().map(Value::from_json).collect()),
            Json::Object(o) => Value::record(
                o.iter()
                    .map(|(k, v)| (k.clone(), Value::from_json(v)))
                    .collect(),
            ),
        }
    }
}

impl Value {
    /// Whether this list, record or table is known to have the shape
    /// `key` (see [`Schema::shape_key`]).
    pub(crate) fn has_shape(&self, key: u64) -> bool {
        match self {
            Value::List(l) => l.has_shape(key),
            Value::Record(r) => r.has_shape(key),
            Value::Table(t) => t.has_shape(key),
            _ => false,
        }
    }

    pub(crate) fn set_shape(&self, key: u64) {
        match self {
            Value::List(l) => l.set_shape(key),
            Value::Record(r) => r.set_shape(key),
            Value::Table(t) => t.set_shape(key),
            _ => {}
        }
    }

    /// Whether this value is a list, table or record whose payload no
    /// other value holds.
    pub(crate) fn held_once(&self) -> bool {
        match self {
            Value::List(a) => Arc::strong_count(a) == 1,
            Value::Table(a) => Arc::strong_count(a) == 1,
            Value::Record(r) => r.is_unique(),
            _ => false,
        }
    }

    /// Whether letting go of the value frees nothing: a number, yes/no,
    /// `missing`, or a text or answer kept in the value itself. Such a
    /// value can be forgotten instead of dropped.
    #[inline(always)]
    pub(crate) fn is_plain(&self) -> bool {
        match self {
            Value::Int(_) | Value::Num(_) | Value::Bool(_) | Value::Missing => true,
            Value::Text(t) | Value::Choice(t) => t.is_inline(),
            _ => false,
        }
    }
}

impl From<&str> for Value {
    fn from(s: &str) -> Value {
        Value::text(s)
    }
}

impl From<String> for Value {
    fn from(s: String) -> Value {
        Value::text(s)
    }
}

/// Equality as prom sees it: numbers compare by value, and an answer of a
/// choice equals the text with the same spelling. A value of a choice with
/// fields (a record with a `kind`) equals the answer it is: `n is ask`.
impl PartialEq for Value {
    fn eq(&self, other: &Value) -> bool {
        use Value::*;
        match (self, other) {
            (Text(a) | Choice(a), Text(b) | Choice(b)) => a == b,
            (Record(r), Text(c) | Choice(c)) | (Text(c) | Choice(c), Record(r)) => {
                matches!(r.kind(), Some(Text(k) | Choice(k)) if k == c)
            }
            (Int(_) | Num(_), Int(_) | Num(_)) => self.as_f64() == other.as_f64(),
            (Bool(a), Bool(b)) => a == b,
            (Missing, Missing) => true,
            (List(a), List(b)) => a == b,
            (Record(a), Record(b)) => a == b,
            (Table(a), Table(b)) => a == b,
            _ => false,
        }
    }
}

impl fmt::Display for Value {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Value::Text(s) | Value::Choice(s) => write!(f, "{s}"),
            Value::Bool(true) => write!(f, "yes"),
            Value::Bool(false) => write!(f, "no"),
            Value::Missing => write!(f, "missing"),
            // As JSON writes it, without making the JSON first.
            Value::Int(n) => write!(f, "{n}"),
            other => write!(f, "{}", other.to_json()),
        }
    }
}

/// The shape an answer must have.
///
/// A record type may hold itself, directly or through other records
/// (`stmt has:` with `body: list of stmt`). Its shape is then a graph, not
/// a tree: where the record is met again inside itself, the shape is
/// [`Schema::Again`], which points back to the record above it. The pointer
/// is weak, so a shape owns its parts and is freed like any other value;
/// only the record at the top holds its fields.
#[derive(Clone, Debug)]
pub enum Schema {
    Text,
    Number,
    Integer,
    Bool,
    List(Box<Schema>),
    /// `table of T`: a JSON object whose values all have the shape T.
    Table(Box<Schema>),
    Choice {
        name: Option<String>,
        options: Vec<(String, Option<String>)>,
    },
    Record {
        name: String,
        fields: Arc<Vec<FieldSchema>>,
        /// Tells this shape apart from every other (see [`Schema::new_id`]).
        id: u64,
    },
    /// A record met again inside itself: the fields of the
    /// [`Schema::Record`] of the same name above it.
    Again {
        name: String,
        fields: Weak<Vec<FieldSchema>>,
        /// The `id` of the record above.
        id: u64,
    },
    /// A choice whose options carry fields (a variant record): a record
    /// with a `kind`, the option, and the fields of that option. JSON:
    /// `{"kind": "ask", ...}`.
    Variant {
        name: String,
        options: Arc<Vec<OptionSchema>>,
        /// Tells this shape apart from every other (see [`Schema::new_id`]).
        id: u64,
    },
    /// A choice with fields met again inside itself, like [`Schema::Again`].
    AgainVariant {
        name: String,
        options: Weak<Vec<OptionSchema>>,
        /// The `id` of the choice above.
        id: u64,
    },
    /// Shape not known (only for values that never reach the AI).
    Any,
}

#[derive(Debug)]
pub struct FieldSchema {
    pub name: String,
    pub schema: Schema,
    pub optional: bool,
    pub desc: Option<String>,
    /// Where the field was found in the last record checked against the
    /// shape (records of one type keep their fields in one order), so a
    /// long list of them is checked without searching each.
    pub at: std::sync::atomic::AtomicU32,
}

impl FieldSchema {
    pub fn new(
        name: impl Into<String>,
        schema: Schema,
        optional: bool,
        desc: Option<String>,
    ) -> FieldSchema {
        FieldSchema {
            name: name.into(),
            schema,
            optional,
            desc,
            at: Default::default(),
        }
    }
}

impl Clone for FieldSchema {
    fn clone(&self) -> FieldSchema {
        FieldSchema::new(
            self.name.clone(),
            self.schema.clone(),
            self.optional,
            self.desc.clone(),
        )
    }
}

/// One option of a [`Schema::Variant`]. An option without fields has
/// `fields` empty.
#[derive(Clone, Debug)]
pub struct OptionSchema {
    pub name: String,
    pub desc: Option<String>,
    pub fields: Vec<FieldSchema>,
}

impl OptionSchema {
    /// The option a value of a choice with fields is: its `kind`.
    fn of<'o>(options: &'o [OptionSchema], v: &Value) -> Option<&'o OptionSchema> {
        let kind = match v {
            Value::Record(r) => match r.kind() {
                Some(Value::Text(k) | Value::Choice(k)) => k.clone(),
                _ => return None,
            },
            Value::Text(k) | Value::Choice(k) => k.clone(),
            _ => return None,
        };
        options.iter().find(|o| *kind == *o.name)
    }
}

/// The records that hold themselves in a shape, for `$defs`: the name each
/// is given there, by the address of its fields.
#[derive(Default)]
struct Defs {
    names: HashMap<usize, String>,
    taken: HashSet<String>,
    out: Map<String, Json>,
}

impl Defs {
    /// Give the shape at address `at` a name under `$defs`.
    fn name(&mut self, at: usize, name: &str) {
        if !self.names.contains_key(&at) {
            let mut key = name.to_string();
            let mut n = 1;
            while !self.taken.insert(key.clone()) {
                n += 1;
                key = format!("{name}_{n}");
            }
            self.names.insert(at, key);
        }
    }
}

impl Schema {
    /// The shape of a record with these fields.
    pub fn record(name: impl Into<String>, fields: Vec<FieldSchema>) -> Schema {
        Schema::Record {
            name: name.into(),
            fields: Arc::new(fields),
            id: Schema::new_id(),
        }
    }

    /// A number no other record or choice shape has had in this process,
    /// for the `id` of a new one: a payload remembers the shape it has by
    /// it ([`Payload`]), and values outlive the shapes they were checked
    /// against.
    pub fn new_id() -> u64 {
        static NEXT: AtomicU64 = AtomicU64::new(16);
        NEXT.fetch_add(1, Ordering::Relaxed)
    }

    /// The fields of a record, for a [`Schema::Record`] or a
    /// [`Schema::Again`].
    pub fn fields(&self) -> Option<Arc<Vec<FieldSchema>>> {
        match self {
            Schema::Record { fields, .. } => Some(fields.clone()),
            Schema::Again { fields, .. } => fields.upgrade(),
            _ => None,
        }
    }

    /// Whether the shape holds a record inside itself.
    pub fn is_recursive(&self) -> bool {
        match self {
            Schema::Again { .. } | Schema::AgainVariant { .. } => true,
            Schema::List(i) | Schema::Table(i) => i.is_recursive(),
            Schema::Record { fields, .. } => fields.iter().any(|f| f.schema.is_recursive()),
            Schema::Variant { options, .. } => options
                .iter()
                .any(|o| o.fields.iter().any(|f| f.schema.is_recursive())),
            _ => false,
        }
    }

    /// [`Schema::Again`] as the record it points back to. A record whose
    /// top is gone (it never is while the shape is used) has no known
    /// shape.
    fn again(&self) -> Option<Schema> {
        match self {
            Schema::Again { name, fields, id } => Some(match fields.upgrade() {
                Some(fields) => Schema::Record {
                    name: name.clone(),
                    fields,
                    id: *id,
                },
                None => Schema::Any,
            }),
            Schema::AgainVariant { name, options, id } => Some(match options.upgrade() {
                Some(options) => Schema::Variant {
                    name: name.clone(),
                    options,
                    id: *id,
                },
                None => Schema::Any,
            }),
            _ => None,
        }
    }

    /// JSON Schema for structured outputs: every object closed, every field
    /// listed as required, optional fields nullable. A record that holds
    /// itself is written once under `$defs` and referred to with `$ref`.
    pub fn to_json_schema(&self) -> Json {
        let mut defs = Defs::default();
        self.find_again(&mut defs, &mut HashSet::new());
        let mut out = self.json_schema(&mut defs);
        if !defs.out.is_empty() {
            out["$defs"] = Json::Object(defs.out);
        }
        out
    }

    /// Name, for `$defs`, every record a [`Schema::Again`] points to.
    fn find_again(&self, defs: &mut Defs, seen: &mut HashSet<usize>) {
        match self {
            Schema::List(i) | Schema::Table(i) => i.find_again(defs, seen),
            Schema::Record { fields, .. } => {
                if seen.insert(Arc::as_ptr(fields) as usize) {
                    for f in fields.iter() {
                        f.schema.find_again(defs, seen);
                    }
                }
            }
            Schema::Variant { options, .. } => {
                if seen.insert(Arc::as_ptr(options) as usize) {
                    for f in options.iter().flat_map(|o| &o.fields) {
                        f.schema.find_again(defs, seen);
                    }
                }
            }
            Schema::Again { name, fields, .. } => {
                defs.name(Weak::as_ptr(fields) as usize, name);
            }
            Schema::AgainVariant { name, options, .. } => {
                defs.name(Weak::as_ptr(options) as usize, name);
            }
            _ => {}
        }
    }

    fn json_schema(&self, defs: &mut Defs) -> Json {
        match self {
            Schema::Text | Schema::Any => json!({"type": "string"}),
            Schema::Number => json!({"type": "number"}),
            Schema::Integer => json!({"type": "integer"}),
            Schema::Bool => json!({"type": "boolean"}),
            Schema::List(inner) => json!({"type": "array", "items": inner.json_schema(defs)}),
            // Structured outputs only take `additionalProperties: false`, so
            // `prom check` never lets a table be (part of) an answer (E0257).
            // This form is for documentation and other readers.
            Schema::Table(inner) => {
                json!({"type": "object", "additionalProperties": inner.json_schema(defs)})
            }
            Schema::Choice { options, .. } => {
                let names: Vec<&str> = options.iter().map(|(n, _)| n.as_str()).collect();
                let mut s = json!({"type": "string", "enum": names});
                let described: Vec<String> = options
                    .iter()
                    .filter_map(|(n, d)| d.as_ref().map(|d| format!("{n}: {d}")))
                    .collect();
                if !described.is_empty() {
                    s["description"] = Json::String(described.join("; "));
                }
                s
            }
            Schema::Record { fields, .. } => {
                let at = Arc::as_ptr(fields) as usize;
                let Some(key) = defs.names.get(&at).cloned() else {
                    return Schema::object(fields, defs);
                };
                if !defs.out.contains_key(&key) {
                    // Taken before the fields are written, so the record
                    // inside itself is a `$ref`.
                    defs.out.insert(key.clone(), Json::Null);
                    let body = Schema::object(fields, defs);
                    defs.out.insert(key.clone(), body);
                }
                json!({"$ref": format!("#/$defs/{key}")})
            }
            Schema::Again { fields, .. } => {
                let at = Weak::as_ptr(fields) as usize;
                match defs.names.get(&at) {
                    Some(key) => json!({"$ref": format!("#/$defs/{key}")}),
                    None => json!({"type": "string"}),
                }
            }
            // `anyOf` a closed object for each option, told apart by the
            // `const` of its `kind`.
            Schema::Variant { options, .. } => {
                let at = Arc::as_ptr(options) as usize;
                let Some(key) = defs.names.get(&at).cloned() else {
                    return Schema::variant(options, defs);
                };
                if !defs.out.contains_key(&key) {
                    defs.out.insert(key.clone(), Json::Null);
                    let body = Schema::variant(options, defs);
                    defs.out.insert(key.clone(), body);
                }
                json!({"$ref": format!("#/$defs/{key}")})
            }
            Schema::AgainVariant { options, .. } => {
                let at = Weak::as_ptr(options) as usize;
                match defs.names.get(&at) {
                    Some(key) => json!({"$ref": format!("#/$defs/{key}")}),
                    None => json!({"type": "string"}),
                }
            }
        }
    }

    fn variant(options: &[OptionSchema], defs: &mut Defs) -> Json {
        let any: Vec<Json> = options
            .iter()
            .map(|o| {
                let mut obj = Schema::object(&o.fields, defs);
                let mut kind = json!({"type": "string", "const": o.name});
                if let Some(d) = &o.desc {
                    kind["description"] = Json::String(d.clone());
                }
                obj["properties"]["kind"] = kind;
                let mut required = vec![json!("kind")];
                required.extend(o.fields.iter().map(|f| json!(f.name)));
                obj["required"] = Json::Array(required);
                obj
            })
            .collect();
        json!({"anyOf": any})
    }

    fn object(fields: &[FieldSchema], defs: &mut Defs) -> Json {
        let mut props = Map::new();
        for f in fields {
            let mut fs = f.schema.json_schema(defs);
            if f.optional {
                fs = json!({"anyOf": [fs, {"type": "null"}]});
            }
            if let Some(d) = &f.desc {
                fs["description"] = Json::String(d.clone());
            }
            props.insert(f.name.clone(), fs);
        }
        let required: Vec<&str> = fields.iter().map(|f| f.name.as_str()).collect();
        json!({"type": "object", "properties": props, "required": required, "additionalProperties": false})
    }

    /// Give a value of the program this shape, for an input of a flow
    /// (core.md §5.6). Like reading its JSON form with [`Schema::read`], but
    /// records are open: a record keeps the fields its type does not
    /// declare, as they are, and only the declared ones are checked; an
    /// optional field left out stays left out (it reads as `missing`). A
    /// value that already has the shape is kept as it is (shared, not
    /// copied).
    ///
    /// Answers of the AI are read with [`Schema::read`] instead, which keeps
    /// only the declared fields.
    pub fn conform(&self, v: &Value) -> Result<Value, String> {
        if self.fits(v) {
            return Ok(v.clone());
        }
        if let Some(s) = self.again() {
            return s.conform(v);
        }
        match (self, v) {
            (Schema::List(inner), Value::List(items)) => items
                .iter()
                .map(|i| inner.conform(i))
                .collect::<Result<_, _>>()
                .map(Value::list),
            // A JSON object (read as a record) given where a table is expected.
            (Schema::Table(inner), Value::Record(r)) => r
                .iter()
                .map(|(k, v)| {
                    inner
                        .conform(v)
                        .map(|v| (Text::from(&**k), v))
                        .map_err(|e| format!("`{k}`: {e}"))
                })
                .collect::<Result<_, _>>()
                .map(Value::table_of),
            (Schema::Table(inner), Value::Table(r)) => r
                .iter()
                .map(|(k, v)| {
                    inner
                        .conform(v)
                        .map(|v| (k.clone(), v))
                        .map_err(|e| format!("`{k}`: {e}"))
                })
                .collect::<Result<_, _>>()
                .map(Value::table_of),
            (Schema::Record { name, fields, .. }, Value::Record(r)) => {
                conform_fields(name, fields, r.to_fields()).map(Value::from_fields)
            }
            // A record with a `kind`, or the bare answer of an option
            // whose fields may all be missing.
            (
                Schema::Variant { name, options, .. },
                Value::Record(_) | Value::Text(_) | Value::Choice(_),
            ) => {
                let Some(o) = OptionSchema::of(options, v) else {
                    return self.read(&v.to_json());
                };
                let mut r = match v {
                    Value::Record(r) => r.to_fields(),
                    _ => Fields::new(),
                };
                r.insert(name_kind(), Value::Choice(o.name.as_str().into()));
                conform_fields(&format!("{name}.{}", o.name), &o.fields, r).map(Value::from_fields)
            }
            _ => self.read(&v.to_json()),
        }
    }

    /// The record shape this is: a [`Schema::Record`], or the record a
    /// [`Schema::Again`] points back to.
    pub(crate) fn record_shape(&self) -> Option<Schema> {
        match self {
            Schema::Record { .. } => Some(self.clone()),
            Schema::Again { .. } => self.again().filter(|s| matches!(s, Schema::Record { .. })),
            _ => None,
        }
    }

    /// Whether a record that has a shape still has it once a field of
    /// shape `field` is set to `v` (`None`: a field the type does not
    /// declare, which keeps any value).
    pub(crate) fn fits_field(field: Option<&FieldSchema>, v: &Value) -> bool {
        match (field, v) {
            (None, _) => true,
            (Some(f), Value::Missing) => f.optional,
            (Some(f), v) => f.schema.fits(v),
        }
    }

    /// Remembers that `v`, given by [`Schema::conform`], has this shape.
    pub fn mark(&self, v: &Value) {
        if let Some(k) = self.shape_key() {
            v.set_shape(k);
        }
    }

    /// What a [`Payload`] that has this shape remembers.
    pub(crate) fn shape_key(&self) -> Option<u64> {
        match self.again() {
            Some(s) => s.key(),
            None => self.key(),
        }
    }

    /// Whether `self.conform(v)` gives `v` back unchanged, down to the kind
    /// of every value inside (a `kind` read as text is fine: it equals the
    /// answer it spells). `false` when in doubt.
    ///
    /// A list, record or table found to fit remembers it ([`Payload`]), so
    /// it is not looked into again.
    fn fits(&self, v: &Value) -> bool {
        self.fits_keyed(self.key(), v)
    }

    /// [`Schema::fits`], `key` being `self.key()` (worked out once for
    /// the items of a list).
    #[inline]
    fn fits_keyed(&self, key: Option<u64>, v: &Value) -> bool {
        let payload_shape = |k: u64| match v {
            Value::List(l) => Some((l.has_shape(k), &l.shape)),
            Value::Record(r) => Some((r.has_shape(k), r.shape_cell())),
            Value::Table(t) => Some((t.has_shape(k), &t.shape)),
            _ => None,
        };
        let Some((k, (known, shape))) = key.and_then(|k| Some((k, payload_shape(k)?))) else {
            return self.fits_here(v);
        };
        if known {
            return true;
        }
        let ok = self.fits_here(v);
        if ok {
            shape.store(k, Ordering::Relaxed);
        }
        ok
    }

    fn fits_here(&self, v: &Value) -> bool {
        match (self, v) {
            // A record met again inside itself: the fields of the one above.
            (Schema::Again { fields, .. }, _) => match (fields.upgrade(), v) {
                (Some(fields), Value::Record(r)) => fields_fit(&fields, r),
                (Some(_), _) => false,
                (None, _) => Schema::Any.fits(v),
            },
            // Untyped: JSON turns answers into text and numbers that are not
            // finite into `missing`.
            (Schema::Any, Value::Text(_) | Value::Int(_) | Value::Bool(_) | Value::Missing) => true,
            (Schema::Any, Value::Num(n)) => n.is_finite(),
            (Schema::Any, Value::List(items)) => items.iter().all(|i| self.fits(i)),
            (Schema::Any, Value::Record(r)) => r.values().all(|i| self.fits(i)),
            (Schema::Any, Value::Table(t)) => t.values_unordered().all(|i| self.fits(i)),
            (Schema::Text, Value::Text(_)) => true,
            (Schema::Integer, Value::Int(_)) => true,
            (Schema::Number, Value::Int(_)) => true,
            (Schema::Number, Value::Num(n)) => n.is_finite(),
            (Schema::Bool, Value::Bool(_)) => true,
            (Schema::List(inner), Value::List(items)) => {
                let key = inner.key();
                items.iter().all(|i| inner.fits_keyed(key, i))
            }
            (Schema::Table(inner), Value::Table(t)) => {
                let key = inner.key();
                t.values_unordered().all(|v| inner.fits_keyed(key, v))
            }
            (Schema::Choice { options, .. }, Value::Choice(s)) => {
                options.iter().any(|(n, _)| *s == **n)
            }
            // Fields the type does not declare are kept as they are.
            (Schema::Record { fields, .. }, Value::Record(r)) => fields_fit(fields, r),
            (Schema::AgainVariant { options, .. }, _) => match (options.upgrade(), v) {
                (Some(options), Value::Record(r)) => {
                    OptionSchema::of(&options, v).is_some_and(|o| fields_fit(&o.fields, r))
                }
                (Some(_), _) => false,
                (None, _) => Schema::Any.fits(v),
            },
            (Schema::Variant { options, .. }, Value::Record(r)) => {
                OptionSchema::of(options, v).is_some_and(|o| fields_fit(&o.fields, r))
            }
            _ => false,
        }
    }

    /// What a [`Payload`] knows this shape by: the `id` of a record (or of
    /// a choice with fields), or a number for text, numbers and yes/no; then
    /// the lists and tables around it, two bits each, in the low 24 bits.
    /// `None` for shapes not worth keeping (choices, `Any`) and lists more
    /// than 11 deep.
    fn key(&self) -> Option<u64> {
        let wrap = |inner: &Schema, bits: u64| {
            let k = inner.key()?;
            let around = k & 0xff_ffff;
            (around < 1 << 22).then_some((k & !0xff_ffff) | (around << 2) | bits)
        };
        let base = |id: u64| Some(id << 24);
        match self {
            Schema::Text => base(1),
            Schema::Integer => base(2),
            Schema::Number => base(3),
            Schema::Bool => base(4),
            Schema::Record { id, .. }
            | Schema::Again { id, .. }
            | Schema::Variant { id, .. }
            | Schema::AgainVariant { id, .. } => base(*id),
            Schema::List(inner) => wrap(inner, 1),
            Schema::Table(inner) => wrap(inner, 2),
            Schema::Choice { .. } | Schema::Any => None,
        }
    }

    /// Read an answer in this shape, rejecting anything else.
    pub fn read(&self, j: &Json) -> Result<Value, String> {
        match (self, j) {
            (Schema::Again { .. }, _) => self.again().unwrap_or(Schema::Any).read(j),
            (Schema::Any, _) => Ok(Value::from_json(j)),
            (Schema::Text, Json::String(s)) => Ok(Value::text(s.as_str())),
            (Schema::Integer, Json::Number(n)) => n
                .as_i64()
                .map(Value::Int)
                .ok_or_else(|| format!("expected a whole number, got {n}")),
            (Schema::Number, Json::Number(n)) => Ok(n
                .as_i64()
                .map(Value::Int)
                .unwrap_or_else(|| Value::Num(n.as_f64().unwrap_or(0.0)))),
            (Schema::Bool, Json::Bool(b)) => Ok(Value::Bool(*b)),
            (Schema::List(inner), Json::Array(items)) => items
                .iter()
                .map(|i| inner.read(i))
                .collect::<Result<_, _>>()
                .map(Value::list),
            (Schema::Table(inner), Json::Object(o)) => o
                .iter()
                .map(|(k, v)| {
                    inner
                        .read(v)
                        .map(|v| (Text::from(k.as_str()), v))
                        .map_err(|e| format!("`{k}`: {e}"))
                })
                .collect::<Result<_, _>>()
                .map(Value::table_of),
            (Schema::Choice { options, .. }, Json::String(s)) => {
                if options.iter().any(|(n, _)| n == s) {
                    Ok(Value::Choice(s.as_str().into()))
                } else {
                    let names: Vec<&str> = options.iter().map(|(n, _)| n.as_str()).collect();
                    Err(format!("`{s}` is not one of: {}", names.join(", ")))
                }
            }
            (Schema::AgainVariant { .. }, _) => self.again().unwrap_or(Schema::Any).read(j),
            (Schema::Variant { name, options, .. }, Json::Object(o)) => {
                let kind = match o.get("kind") {
                    Some(Json::String(k)) => k,
                    Some(other) => {
                        return Err(format!("`kind` of {name} must be text, got {other}"));
                    }
                    None => return Err(format!("{name} needs a `kind`: which option it is")),
                };
                let Some(opt) = options.iter().find(|x| x.name == *kind) else {
                    let names: Vec<&str> = options.iter().map(|x| x.name.as_str()).collect();
                    return Err(format!("`{kind}` is not one of: {}", names.join(", ")));
                };
                let full = format!("{name}.{}", opt.name);
                let mut out = read_fields(&full, &opt.fields, o)?;
                out.insert(name_kind(), Value::Choice(opt.name.as_str().into()));
                Ok(Value::from_fields(out))
            }
            // The answer of an option without fields, written bare.
            (Schema::Variant { options, .. }, Json::String(s))
                if options.iter().any(|o| o.name == *s && o.fields.is_empty()) =>
            {
                Ok(Value::record(BTreeMap::from([(
                    "kind".to_string(),
                    Value::Choice(s.as_str().into()),
                )])))
            }
            (Schema::Record { name, fields, .. }, Json::Object(o)) => {
                read_fields(name, fields, o).map(Value::from_fields)
            }
            (s, other) => Err(format!("expected {}, got {other}", s.describe())),
        }
    }

    /// An answer outside the list, for a question whose next `when` has
    /// `otherwise` (core.md §5.4): an answer of a choice, or of a choice
    /// with fields, that is none of its options. `None` for other shapes.
    pub fn outside(&self, j: &Json) -> Option<Value> {
        let text = |j: &Json| match j {
            Json::String(s) => s.clone(),
            Json::Null => String::new(),
            other => other.to_string(),
        };
        match self {
            Schema::Choice { .. } => Some(Value::Choice(text(j).into())),
            Schema::Variant { .. } | Schema::AgainVariant { .. } => {
                let kind = match j {
                    Json::Object(o) => text(o.get("kind").unwrap_or(&Json::Null)),
                    other => text(other),
                };
                Some(Value::record(BTreeMap::from([(
                    "kind".to_string(),
                    Value::Choice(kind.into()),
                )])))
            }
            _ => None,
        }
    }

    pub fn describe(&self) -> String {
        match self {
            Schema::Text => "text".into(),
            Schema::Number => "number".into(),
            Schema::Integer => "integer".into(),
            Schema::Bool => "yes/no".into(),
            Schema::List(i) => format!("list of {}", i.describe()),
            Schema::Table(i) => format!("table of {}", i.describe()),
            Schema::Choice { name: Some(n), .. } => n.clone(),
            Schema::Choice { options, .. } => format!(
                "one of {}",
                options
                    .iter()
                    .map(|(n, _)| n.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            Schema::Record { name, .. }
            | Schema::Again { name, .. }
            | Schema::Variant { name, .. }
            | Schema::AgainVariant { name, .. } => name.clone(),
            Schema::Any => "any value".into(),
        }
    }
}

/// The declared fields of a record read from JSON; the rest are left out.
fn read_fields(
    name: &str,
    fields: &[FieldSchema],
    o: &Map<String, Json>,
) -> Result<Fields, String> {
    let mut out = Fields::new();
    for f in fields.iter() {
        match o.get(&f.name) {
            None | Some(Json::Null) if f.optional => {
                out.insert_str(&f.name, Value::Missing);
            }
            None | Some(Json::Null) => {
                return Err(format!("{name} is missing `{}`", f.name));
            }
            Some(v) => {
                out.insert_str(
                    &f.name,
                    f.schema.read(v).map_err(|e| format!("{}: {e}", f.name))?,
                );
            }
        }
    }
    Ok(out)
}

/// `kind`, the field that says which option a value of a choice with
/// fields is.
pub(crate) fn name_kind() -> Name {
    static KIND: OnceLock<Name> = OnceLock::new();
    KIND.get_or_init(|| name("kind")).clone()
}

/// A record given the shape of `fields`; the fields they do not declare
/// are kept as they are.
fn conform_fields(name: &str, fields: &[FieldSchema], r: Fields) -> Result<Fields, String> {
    let mut out = r;
    for f in fields.iter() {
        match out.get(&f.name) {
            // An optional field left out stays left out (it reads as
            // `missing`), as the typed engines keep it (spec/typed.md §6.9).
            None | Some(Value::Missing) if f.optional => {}
            None | Some(Value::Missing) => {
                return Err(format!("{name} is missing `{}`", f.name));
            }
            Some(v) => {
                let v = f
                    .schema
                    .conform(v)
                    .map_err(|e| format!("{}: {e}", f.name))?;
                out.insert_str(&f.name, v);
            }
        }
    }
    Ok(out)
}

/// Whether every field of `fields` is in `r` and fits its shape.
fn fields_fit(fields: &[FieldSchema], r: &FieldSlice) -> bool {
    fields.iter().all(|f| match r.get_at(&f.name, &f.at) {
        Some(Value::Missing) | None => f.optional,
        Some(v) => f.schema.fits(v),
    })
}

/// Hashes addresses: they are not chosen by anyone, so a fast mix is
/// enough.
#[derive(Default, Clone, Copy)]
pub(crate) struct BuildAddress;

impl std::hash::BuildHasher for BuildAddress {
    type Hasher = AddressHasher;
    fn build_hasher(&self) -> AddressHasher {
        AddressHasher(0)
    }
}

pub(crate) struct AddressHasher(u64);

impl std::hash::Hasher for AddressHasher {
    fn finish(&self) -> u64 {
        self.0 ^ (self.0 >> 29)
    }
    fn write(&mut self, bytes: &[u8]) {
        for b in bytes {
            self.write_u64(*b as u64);
        }
    }
    fn write_u64(&mut self, n: u64) {
        self.0 = (self.0.rotate_left(5) ^ n).wrapping_mul(0x517c_c1b7_2722_0a95);
    }
    fn write_u32(&mut self, n: u32) {
        self.write_u64(n as u64);
    }
    fn write_usize(&mut self, n: usize) {
        self.write_u64(n as u64);
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A tree of records as the prom parser gives one: records of several
    /// sizes, lists of them, short and long texts, nested `depth` deep.
    fn tree(seed: i64, depth: u32) -> Value {
        let mut fields = BTreeMap::new();
        fields.insert("line".to_string(), Value::Int(seed));
        fields.insert("kind".to_string(), Value::Choice(Text::from("binary")));
        fields.insert(
            "text".to_string(),
            Value::text(if seed % 3 == 0 {
                "a text much longer than fourteen bytes"
            } else {
                "short"
            }),
        );
        if depth > 0 {
            let items = (0..(seed % 4)).map(|i| tree(seed + i, depth - 1)).collect();
            fields.insert("items".to_string(), Value::list(items));
            fields.insert("left".to_string(), tree(seed * 2, depth - 1));
        }
        for extra in 0..(seed % 5) {
            fields.insert(format!("x{extra}"), Value::Int(extra));
        }
        Value::record(fields)
    }

    /// Records made on threads that run programs and let go of on another
    /// (spec/typed.md §6.49): the blocks go through the pool and back, and
    /// every record made from them is whole; trees let go of nested, a
    /// record or list still held elsewhere kept.
    #[test]
    fn records_let_go_on_another_thread_come_back_whole() {
        let (rounds, n) = if cfg!(miri) { (2, 3) } else { (6, 400) };
        let kept_elsewhere = tree(7, 3);
        for round in 0..rounds {
            let made: Vec<Value> = std::thread::spawn(move || {
                makes_records();
                (0..n).map(|i| tree(i + round, 3)).collect()
            })
            .join()
            .unwrap();
            for (i, v) in made.iter().enumerate() {
                assert!(*v == tree(i as i64 + round, 3), "round {round}, tree {i}");
            }
            let shared = made.first().cloned();
            let with_shared = Value::list(vec![kept_elsewhere.clone(), Value::Int(1)]);
            drop(made);
            drop(with_shared);
            if let Some(v) = shared {
                assert!(v == tree(round, 3));
            }
        }
        assert!(kept_elsewhere == tree(7, 3));
    }

    #[test]
    fn optional_fields_are_nullable_and_required() {
        let s = Schema::record(
            "assessment",
            vec![
                FieldSchema::new("eligible", Schema::Bool, false, None),
                FieldSchema::new("amount", Schema::Number, true, Some("VND".into())),
            ],
        );
        let j = s.to_json_schema();
        assert_eq!(j["required"], json!(["eligible", "amount"]));
        assert_eq!(
            j["properties"]["amount"]["anyOf"][1],
            json!({"type": "null"})
        );
        let v = s.read(&json!({"eligible": true, "amount": null})).unwrap();
        let Value::Record(r) = v else { panic!() };
        assert_eq!(r["amount"], Value::Missing);
    }

    /// `stmt has:` with `body: list of stmt`, built as the runtime builds it.
    fn stmt() -> Schema {
        let id = Schema::new_id();
        let fields = Arc::new_cyclic(|me: &Weak<Vec<FieldSchema>>| {
            vec![
                field("name", Schema::Text, false),
                field(
                    "body",
                    Schema::List(Box::new(Schema::Again {
                        name: "stmt".into(),
                        fields: me.clone(),
                        id,
                    })),
                    false,
                ),
            ]
        });
        Schema::Record {
            name: "stmt".into(),
            fields,
            id,
        }
    }

    #[test]
    fn a_record_inside_itself_is_a_ref() {
        let s = stmt();
        assert!(s.is_recursive());
        let item = json!({
            "type": "object",
            "properties": {
                "name": {"type": "string"},
                "body": {"type": "array", "items": {"$ref": "#/$defs/stmt"}},
            },
            "required": ["name", "body"],
            "additionalProperties": false,
        });
        assert_eq!(
            s.to_json_schema(),
            json!({"$ref": "#/$defs/stmt", "$defs": {"stmt": item}})
        );
        let list = Schema::List(Box::new(s));
        assert_eq!(
            list.to_json_schema(),
            json!({"type": "array", "items": {"$ref": "#/$defs/stmt"}, "$defs": {"stmt": item}})
        );
        // A record that does not hold itself is written in place.
        let flat = Schema::record("pair", vec![field("x", Schema::Integer, false)]);
        assert!(!flat.is_recursive());
        assert!(flat.to_json_schema().get("$defs").is_none());
    }

    #[test]
    fn a_record_inside_itself_conforms_and_reads() {
        let s = stmt();
        let j = json!({"name": "a", "body": [
            {"name": "b", "body": [{"name": "c", "body": []}]},
            {"name": "d", "body": [], "extra": 1},
        ]});
        let v = Value::from_json(&j);
        let out = s.conform(&v).unwrap();
        assert_eq!(out, v);
        assert_eq!(s.read(&j).unwrap().to_json()["body"][0], j["body"][0]);
        let err = s
            .conform(&Value::from_json(
                &json!({"name": "a", "body": [{"name": "b"}]}),
            ))
            .unwrap_err();
        assert_eq!(err, "body: stmt is missing `body`");
        assert!(
            s.read(&json!({"name": "a", "body": [{"name": 1, "body": []}]}))
                .is_err()
        );
        assert_eq!(Schema::List(Box::new(s)).describe(), "list of stmt");
    }

    #[test]
    fn choice_rejects_unknown_answers() {
        let s = Schema::Choice {
            name: None,
            options: vec![("a".into(), None), ("b".into(), None)],
        };
        assert_eq!(s.read(&json!("a")).unwrap(), Value::Choice("a".into()));
        assert!(s.read(&json!("c")).is_err());
    }

    fn field(name: &str, schema: Schema, optional: bool) -> FieldSchema {
        FieldSchema::new(name, schema, optional, None)
    }

    /// `v` without the fields its records do not declare in `s`.
    fn declared_only(s: &Schema, v: &Value) -> Value {
        match (s, v) {
            (Schema::List(inner), Value::List(items)) => {
                Value::list(items.iter().map(|i| declared_only(inner, i)).collect())
            }
            // An optional field left out reads as `missing`, as reading
            // the JSON form makes it.
            (Schema::Record { fields, .. }, Value::Record(r)) => Value::record(
                fields
                    .iter()
                    .filter_map(|f| match r.get(&f.name) {
                        Some(v) => Some((f.name.clone(), declared_only(&f.schema, v))),
                        None => f.optional.then(|| (f.name.clone(), Value::Missing)),
                    })
                    .collect(),
            ),
            _ => v.clone(),
        }
    }

    /// `conform` gives what reading the JSON form gives, the same kinds all
    /// the way down, or the same error; except that records keep the fields
    /// their type does not declare, and optional fields left out stay left
    /// out.
    #[test]
    fn conform_is_reading_the_json_form() {
        let choice = Schema::Choice {
            name: Some("kind".into()),
            options: vec![("a".into(), None), ("b".into(), None)],
        };
        let record = Schema::record(
            "pair",
            vec![
                field("x", Schema::Integer, false),
                field("note", Schema::Text, true),
            ],
        );
        let schemas = [
            Schema::Any,
            Schema::Text,
            Schema::Number,
            Schema::Integer,
            Schema::Bool,
            Schema::List(Box::new(Schema::Integer)),
            Schema::List(Box::new(Schema::Any)),
            choice.clone(),
            Schema::List(Box::new(choice)),
            record.clone(),
            Schema::List(Box::new(record)),
        ];
        let rec = |pairs: &[(&str, Value)]| {
            Value::record(
                pairs
                    .iter()
                    .map(|(k, v)| (k.to_string(), v.clone()))
                    .collect(),
            )
        };
        let values = [
            Value::text("a"),
            Value::text("c"),
            Value::Choice("a".into()),
            Value::Choice("z".into()),
            Value::Int(3),
            Value::Num(2.5),
            Value::Num(3.0),
            Value::Num(f64::NAN),
            Value::Num(f64::INFINITY),
            Value::Bool(true),
            Value::Missing,
            Value::list(vec![Value::Int(1), Value::Int(2)]),
            Value::list(vec![Value::Int(1), Value::Num(2.5)]),
            Value::list(vec![Value::text("a"), Value::Choice("b".into())]),
            Value::list(vec![Value::Choice("a".into())]),
            Value::list(vec![]),
            rec(&[("x", Value::Int(1)), ("note", Value::text("n"))]),
            rec(&[("x", Value::Int(1)), ("note", Value::Missing)]),
            rec(&[("x", Value::Int(1))]),
            rec(&[("x", Value::Missing), ("note", Value::text("n"))]),
            rec(&[
                ("x", Value::Int(1)),
                ("note", Value::text("n")),
                ("y", Value::Int(2)),
            ]),
            rec(&[("x", Value::Choice("a".into())), ("note", Value::Missing)]),
            Value::list(vec![rec(&[("x", Value::Int(1)), ("note", Value::Missing)])]),
        ];
        for s in &schemas {
            for v in &values {
                let fast = s.conform(v).map(|v| format!("{:?}", declared_only(s, &v)));
                let slow = s.read(&v.to_json()).map(|v| format!("{v:?}"));
                assert_eq!(fast, slow, "{} and {v:?}", s.describe());
            }
        }
    }

    #[test]
    fn conform_keeps_fields_the_type_does_not_declare() {
        let record = Schema::record(
            "pair",
            vec![
                field("x", Schema::Integer, false),
                field("note", Schema::Text, true),
            ],
        );
        let extra = Value::list(vec![Value::Choice("a".into()), Value::Num(1.5)]);
        let v = Value::record(BTreeMap::from([
            ("x".to_string(), Value::Int(1)),
            ("extra".to_string(), extra.clone()),
        ]));
        let Value::Record(r) = record.conform(&v).unwrap() else {
            panic!()
        };
        // `note`, optional and left out, stays left out.
        assert_eq!(r.len(), 2);
        assert!(r.get("note").is_none());
        assert!(matches!(&r["extra"], Value::List(l) if matches!(l[0], Value::Choice(_))));
        // A record that has every declared field is shared as it is.
        let full = Value::record(BTreeMap::from([
            ("x".to_string(), Value::Int(1)),
            ("note".to_string(), Value::Missing),
            ("extra".to_string(), extra),
        ]));
        let out = record.conform(&full).unwrap();
        let (Value::Record(a), Value::Record(b)) = (&full, &out) else {
            panic!()
        };
        assert!(Record::ptr_eq(a, b));
        // The answers of the AI stay closed.
        let Value::Record(read) = record.read(&full.to_json()).unwrap() else {
            panic!()
        };
        assert_eq!(read.len(), 2);
    }

    #[test]
    fn conform_shares_a_value_that_has_the_shape() {
        let list = Value::list(vec![Value::Int(1), Value::Int(2)]);
        let out = Schema::List(Box::new(Schema::Integer))
            .conform(&list)
            .unwrap();
        let (Value::List(a), Value::List(b)) = (&list, &out) else {
            panic!()
        };
        assert!(Arc::ptr_eq(a, b));
    }

    #[test]
    fn tables_are_json_objects() {
        let s = Schema::Table(Box::new(Schema::List(Box::new(Schema::Integer))));
        assert_eq!(
            s.to_json_schema(),
            json!({"type": "object", "additionalProperties": {"type": "array", "items": {"type": "integer"}}})
        );
        let j = json!({"b": [2], "a": [1, 3]});
        let v = s.read(&j).unwrap();
        assert!(matches!(&v, Value::Table(t) if t.keys().eq(["a", "b"])));
        assert_eq!(v.to_json(), j);
        assert!(s.read(&json!({"a": ["x"]})).is_err());
        assert!(s.read(&json!([1])).is_err());
        // An object read without a type is a record; given to a flow where a
        // table is expected, it becomes one, and a table is kept as it is.
        let r = Value::from_json(&j);
        assert!(matches!(r, Value::Record(_)));
        let t = s.conform(&r).unwrap();
        assert!(matches!(t, Value::Table(_)));
        let again = s.conform(&t).unwrap();
        let (Value::Table(a), Value::Table(b)) = (&t, &again) else {
            panic!()
        };
        assert!(Arc::ptr_eq(a, b));
        // A table and a record with the same entries are not equal.
        assert_ne!(t, r);
    }

    #[test]
    fn parts_of_text_count_characters() {
        let t = Text::from("añb€c");
        assert_eq!(t.char_len(), 5);
        let p = t.chars_range(1, 4);
        assert_eq!((p.as_str(), p.char_len()), ("ñb€", 3));
        let q = p.chars_range(2, 9);
        assert_eq!((q.as_str(), q.char_len()), ("€", 1));
        assert_eq!(p.chars_range(3, 1).as_str(), "");
        let pieces: Vec<Text> = t.pieces(t.as_str().split('b')).collect();
        let got: Vec<(&str, usize)> = pieces.iter().map(|x| (x.as_str(), x.char_len())).collect();
        assert_eq!(got, [("añ", 2), ("€c", 2)]);
        assert_eq!(pieces[1].chars_range(1, 2).as_str(), "c");
    }

    /// `split_byte` gives what `pieces` gives for `split` by one ASCII
    /// character and for `lines`: the same texts, the same characters, and
    /// parts of them the same.
    #[test]
    fn texts_split_by_a_byte_are_their_pieces() {
        let long = "a long line of text, longer than a text kept in place";
        let wide = "ünïcödé line, long enough to be a view of the whole €€€";
        let sources = [
            String::new(),
            "\n".into(),
            "a".into(),
            "a\n".into(),
            "a\r\nb\r\n\r\nc\r".into(),
            "x;y;;z;".into(),
            format!("{long}\n{wide}\r\n\nshort\n{wide};{long}\n"),
            format!("{wide}\n{wide}\n€\n"),
        ];
        let same = |a: &[Text], b: &[Text]| {
            assert_eq!(a.len(), b.len());
            for (x, y) in a.iter().zip(b) {
                assert_eq!((x.as_str(), x.char_len()), (y.as_str(), y.char_len()));
                let n = x.char_len();
                for (from, to) in [(0, n), (1, n), (n / 2, n), (0, n / 2 + 1)] {
                    assert_eq!(
                        x.chars_range(from, to).as_str(),
                        y.chars_range(from, to).as_str()
                    );
                }
            }
        };
        for src in &sources {
            // The whole text, and a view inside a longer one.
            let whole = Text::from(src.as_str());
            let padded = Text::from(format!("€{src}€").as_str());
            let inner = padded.chars_range(1, padded.char_len() - 1);
            for t in [&whole, &inner] {
                assert_eq!(t.as_str(), src.as_str());
                let lines: Vec<Text> = t.pieces(t.lines()).collect();
                same(&t.split_byte(b'\n', true), &lines);
                for sep in *b"\n; " {
                    let split: Vec<Text> = t.pieces(t.split(sep as char)).collect();
                    same(&t.split_byte(sep, false), &split);
                }
            }
        }
    }

    /// Values are copied around all the time: four words each.
    #[cfg(target_pointer_width = "64")]
    #[test]
    fn a_value_is_small() {
        assert_eq!(std::mem::size_of::<Value>(), 32);
    }

    /// A name is two words, kept or owned, and `Option<Name>` too.
    #[cfg(target_pointer_width = "64")]
    #[test]
    fn a_name_is_small() {
        assert_eq!(std::mem::size_of::<Name>(), 16);
        assert_eq!(std::mem::size_of::<Option<Name>>(), 16);
    }

    /// JSON objects with ever new keys (what a public `prom serve` may be
    /// sent) keep a bounded number of names for the rest of the process;
    /// the others are owned and freed with their records.
    #[test]
    fn names_from_data_are_kept_in_bounded_number() {
        let before = kept_names();
        for i in 0..20_000 {
            let j: Json = serde_json::from_str(&format!(
                r#"{{"fresh-key-{i}": {{"nested-key-{i}": 1}}, "id": {i}}}"#
            ))
            .unwrap();
            let v = Value::from_json(&j);
            let Value::Record(r) = &v else { panic!() };
            assert_eq!(r.len(), 2);
            assert!(r.get(&format!("fresh-key-{i}")).is_some());
        }
        // Other tests of this process may keep names at the same time:
        // a program's names, a few.
        let grown = kept_names() - before;
        assert!(grown <= DATA_NAMES_KEPT + 1_000, "{grown} names kept");
        // Long names from data are never kept.
        let long = "k".repeat(DATA_NAME_KEPT_LEN + 1);
        assert!(!data_name(&long).is_kept());
    }

    /// Owned and kept names of one text are the same name: equal, ordered,
    /// hashed and looked up alike.
    #[test]
    fn owned_and_kept_names_are_the_same_name() {
        let kept = name("owned-or-kept");
        let owned = Name::owned("owned-or-kept");
        assert!(kept.is_kept() && !owned.is_kept());
        assert!(!Name::ptr_eq(&kept, &owned));
        assert_eq!(kept, owned);
        assert_eq!(kept.cmp(&owned), std::cmp::Ordering::Equal);
        let copy = owned.clone();
        assert!(Name::ptr_eq(&copy, &owned));
        drop(owned);
        assert_eq!(&*copy, "owned-or-kept");
        let mut f = Fields::new();
        f.insert(copy.clone(), Value::Int(1));
        assert!(matches!(f.get_name(&kept), Some(Value::Int(1))));
        let hint = std::sync::atomic::AtomicU32::new(0);
        assert!(matches!(f.get_hinted(&kept, &hint), Some(Value::Int(1))));
        f.insert(kept.clone(), Value::Int(2));
        assert_eq!(f.len(), 1);
        assert!(matches!(f.get_name(&copy), Some(Value::Int(2))));
        let set: HashSet<Name> = [kept, copy].into_iter().collect();
        assert_eq!(set.len(), 1);
    }

    #[test]
    fn appending_never_changes_another_view() {
        let mut a = Text::from("ab");
        a.push_str("c");
        let b = a.clone();
        a.push_str("é");
        assert_eq!((a.as_str(), a.char_len()), ("abcé", 4));
        assert_eq!((b.as_str(), b.char_len()), ("abc", 3));
        let mut part = a.chars_range(1, 3);
        part.push_str("!");
        assert_eq!(part.as_str(), "bc!");
        assert_eq!(a.as_str(), "abcé");
        assert_eq!(a.chars_range(3, 4).as_str(), "é");
    }

    /// Short texts are kept in the value, longer ones share a string; both
    /// read, compare, cut and grow the same way.
    #[test]
    fn short_and_long_texts_behave_alike() {
        let long = "a long text, é and ü, then more words";
        let t = Text::from(long);
        assert!(t.shared_len().is_some());
        for (from, to) in [(0, 1), (2, 6), (12, 20), (10, 37), (30, 99), (5, 5)] {
            let p = t.chars_range(from, to);
            let want: String = long
                .chars()
                .skip(from)
                .take(to.saturating_sub(from))
                .collect();
            assert_eq!(
                (p.as_str(), p.char_len()),
                (want.as_str(), want.chars().count())
            );
            // A part of a part, kept in the value or not.
            let q = p.chars_range(1, 3);
            let want: String = want.chars().skip(1).take(2).collect();
            assert_eq!(q.as_str(), want);
            assert!(q == *want.as_str());
            let inline = q.as_str().len() <= INLINE;
            assert_eq!(q.is_inline(), inline);
        }
        // Each character is kept in the value.
        let chars = Text::from("héllo, wörld").characters();
        let got: Vec<&str> = chars
            .iter()
            .map(|c| match c {
                Value::Text(t) => t.as_str(),
                _ => unreachable!(),
            })
            .collect();
        assert_eq!(got.concat(), "héllo, wörld");
        assert_eq!(got.len(), 12);
        // Growing a short text past the limit.
        let mut g = Text::from("abc");
        let kept = g.clone();
        for _ in 0..10 {
            g.push_str("é");
        }
        assert_eq!((g.char_len(), g.len()), (13, 23));
        assert!(g.shared_len().is_some());
        assert_eq!(kept.as_str(), "abc");
        // Ordered as strings, and found by `str` in a table.
        let mut keys = [Text::from("b"), Text::from(long), Text::from("ab")];
        keys.sort();
        assert_eq!(
            keys.map(|k| k.to_string()),
            ["a long text, é and ü, then more words", "ab", "b"]
        );
        let mut e = Entries::new();
        e.insert(t.chars_range(2, 6), Value::Int(1));
        assert_eq!(e.get("long"), Some(&Value::Int(1)));
        // Whole numbers written out.
        for n in [0, 7, -5, 1_000_000, i64::MAX, i64::MIN] {
            assert_eq!(Text::of_int(n).as_str(), n.to_string());
        }
        // A part of a long string kept on its own.
        let part = t.chars_range(2, 30).compact();
        assert_eq!(part.shared_len(), Some(part.len()));
    }

    /// A small generator of numbers (xorshift), so the orders the tests of
    /// tables try are the same on every run.
    pub(crate) struct Orders(u64);

    impl Orders {
        pub(crate) fn new(seed: u64) -> Orders {
            Orders(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
        }

        fn below(&mut self, n: usize) -> usize {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 % n as u64) as usize
        }

        /// `items` in an order of its own.
        pub(crate) fn shuffle<T>(&mut self, items: &mut [T]) {
            for i in (1..items.len()).rev() {
                items.swap(i, self.below(i + 1));
            }
        }
    }

    /// Keys of every kind: empty, short, long (kept apart from the table),
    /// prefixes of each other, capitals before small letters, and
    /// characters past ASCII (ordered by code point, as UTF-8 bytes are).
    pub(crate) fn table_keys() -> Vec<String> {
        let mut keys: Vec<String> = [
            "", "a", "ab", "abc", "b", "B", "Z", "z", "é", "ê", "€", "😀", "a b", "a\"b", "key 10",
            "key 2", "key 1",
        ]
        .map(String::from)
        .to_vec();
        keys.push("a long key, longer than a short text can hold in place".into());
        keys.push("a long key, longer than a short text can hold in place!".into());
        keys.extend((0..40).map(|i| format!("name_{i}")));
        keys
    }

    /// The keys of [`table_keys`] added to a table in the given order, with
    /// keys set twice, set to another value first, and removed and added
    /// again on the way. Each key's value is its length.
    pub(crate) fn table_made_in(order: &[String]) -> Entries {
        let mut e = Entries::new();
        for (i, k) in order.iter().enumerate() {
            if i % 3 == 0 {
                e.insert(Text::from(k.as_str()), Value::Bool(true));
            }
            if i % 5 == 0 {
                e.insert(Text::from("gone"), Value::Int(0));
                e.remove(k);
            }
            e.insert(Text::from(k.as_str()), Value::Int(k.len() as i64));
            if i % 7 == 0 {
                e.remove("gone");
            }
        }
        e.remove("gone");
        e
    }

    /// 200 orders of [`table_keys`]: as written, reversed, then shuffled.
    pub(crate) fn table_orders() -> Vec<Vec<String>> {
        let keys = table_keys();
        let mut orders = Orders::new(7);
        (0..200)
            .map(|round| {
                let mut order = keys.clone();
                match round {
                    0 => {}
                    1 => order.reverse(),
                    _ => orders.shuffle(&mut order),
                }
                order
            })
            .collect()
    }

    #[test]
    fn tables_show_their_keys_sorted_whatever_the_order_they_were_made_in() {
        let mut sorted = table_keys();
        sorted.sort();
        let sorted_keys: Vec<Value> = sorted.iter().map(|k| Value::text(k.as_str())).collect();
        let sorted_values: Vec<Value> = sorted.iter().map(|k| Value::Int(k.len() as i64)).collect();
        let mut first: Option<(Value, String, String, String, String)> = None;
        for order in table_orders() {
            let e = table_made_in(&order);
            assert_eq!(e.len(), sorted.len());
            let names =
                |it: &mut dyn Iterator<Item = &str>| it.map(String::from).collect::<Vec<_>>();
            assert_eq!(names(&mut e.keys().map(|k| k.as_str())), sorted);
            assert_eq!(names(&mut e.iter().map(|(k, _)| k.as_str())), sorted);
            assert_eq!(
                names(&mut (&e).into_iter().map(|(k, _)| k.as_str())),
                sorted
            );
            assert_eq!(e.values().cloned().collect::<Vec<_>>(), sorted_values);
            let taken: Vec<String> = e.clone().into_iter().map(|(k, _)| k.to_string()).collect();
            assert_eq!(taken, sorted);
            let t = Value::table_of(e);
            // `keys(t)` as both engines make it.
            let Value::Table(entries) = &t else { panic!() };
            let keys: Vec<Value> = entries.keys().map(|k| Value::Text(k.clone())).collect();
            assert_eq!(keys, sorted_keys);
            // JSON, printing, the form a test or trace writes, the debug form.
            let json = serde_json::to_string(&t.to_json()).unwrap();
            assert!(
                json.starts_with(r#"{"":0,"B":1,"Z":1,"a":1,"a b":3,"#),
                "{json}"
            );
            assert!(
                json.ends_with(r#""z":1,"é":2,"ê":2,"€":3,"😀":4}"#),
                "{json}"
            );
            let shown = (
                t.clone(),
                json,
                t.to_string(),
                crate::trace::literal(&t),
                format!("{t:?}"),
            );
            match &first {
                None => first = Some(shown),
                Some(f) => {
                    assert_eq!(f.0, shown.0, "equal whatever the order");
                    assert_eq!(
                        (&f.1, &f.2, &f.3, &f.4),
                        (&shown.1, &shown.2, &shown.3, &shown.4)
                    );
                }
            }
        }
        // A table with one entry more, or one value changed, is not equal.
        let (t, ..) = first.unwrap();
        let Value::Table(entries) = &t else { panic!() };
        let mut more = (***entries).clone();
        more.insert(Text::from("more"), Value::Int(1));
        assert_ne!(t, Value::table_of(more));
        let mut changed = (***entries).clone();
        changed.insert(Text::from("a"), Value::Int(2));
        assert_ne!(t, Value::table_of(changed));
        // Read from JSON, whatever the order of the object.
        let schema = Schema::Table(Box::new(Schema::Integer));
        let j: Json = serde_json::from_str(r#"{"b": 1, "a": 2, "é": 3, "A": 4}"#).unwrap();
        let read = schema.read(&j).unwrap();
        let Value::Table(r) = &read else { panic!() };
        assert!(r.keys().map(|k| k.as_str()).eq(["A", "a", "b", "é"]));
    }

    #[test]
    fn a_changed_table_is_a_copy_when_shared() {
        let mut a = Value::table_of(Entries::from([
            (Text::from("y"), Value::Int(2)),
            (Text::from("x"), Value::Int(1)),
        ]));
        let b = a.clone();
        let Value::Table(t) = &mut a else { panic!() };
        Arc::make_mut(t).insert(Text::from("z"), Value::Int(3));
        Arc::make_mut(t).remove("x");
        assert_eq!(b.to_string(), r#"{"x":1,"y":2}"#);
        assert_eq!(a.to_string(), r#"{"y":2,"z":3}"#);
        assert_eq!(crate::trace::literal(&a), "{ y: 2, z: 3 }");
    }
}
