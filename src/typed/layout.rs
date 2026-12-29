//! The layout of every type of a project (spec/typed.md §3), worked out
//! once from the type table ([`Types`]).

use super::mem;
use crate::types::{FieldType, Keys, Type, TypeId, Types};
use crate::value::{Name, Text, name};
use std::borrow::Cow;
use std::collections::HashMap;

/// The most bytes of fields a record kept in place may have (10 words,
/// spec/typed.md §3.5, §6.32: 8 until T32, so that a record of a yes/no,
/// a record of two words and one of a text and two words, each with its
/// `extra` word, is kept in place); its `extra` word and the bits of its
/// optional fields come on top.
pub const IN_PLACE_BYTES: usize = 80;

/// The most bytes of fields an option of a choice with fields kept in
/// place may have (spec/typed.md §6.25): the option word, the `extra` word
/// and the bits of the optional fields come on top, and every value of the
/// choice takes the room of its largest option.
pub const VARIANT_IN_PLACE_BYTES: usize = 48;

/// In a choice with fields kept in place: the option word at 0 (as a
/// choice's: `(n << 1) | 1`, or the address of a counted block holding the
/// text of an answer outside the list), the `extra` word at
/// [`VARIANT_EXTRA`], the option's fields from [`VARIANT_IN_PLACE_FIELDS`].
pub const VARIANT_EXTRA: usize = 8;
pub const VARIANT_IN_PLACE_FIELDS: usize = 16;

/// The layout of a value of one type.
#[derive(Debug)]
pub struct Layout {
    pub size: usize,
    /// 1 or 8.
    pub align: usize,
    pub kind: Kind,
    /// Where the value holds something to count (a shared string, a
    /// block, a `dyn`), relative to its start: what copying adds a count
    /// to and dropping gives one back (spec/typed.md §3.1, §4.1). Empty
    /// for a value copied as bytes.
    pub pointers: Box<[Ptr]>,
}

/// What a value of a layout is.
#[derive(Debug)]
pub enum Kind {
    /// `i64`.
    Integer,
    /// A tag byte at 0 ([`NUMBER_WHOLE`], [`NUMBER_FRACTION`]), then an
    /// `i64` or an `f64` at 8.
    Number,
    /// One byte, 0 or 1.
    YesNo,
    /// A [`Text`] (24 bytes, fixed layout).
    Text,
    /// `bytes`: a [`crate::value::Bytes`], laid out as a [`Text`]
    /// (spec/system.md §5.5).
    Bytes,
    /// `missing` and `nothing`: no bytes, one value.
    Unit,
    /// Today's `Value`, 32 bytes.
    Dyn,
    /// One word: `(n << 1) | 1` for option `n` (counted from 0), or the
    /// address of a counted block holding the [`Text`] of an answer
    /// outside the list (spec/typed.md §3.2).
    Choice { options: Box<[Text]> },
    /// The address of a counted block: the count, the length, the room,
    /// then the items in place ([`mem::LIST_ITEMS`]).
    List { item: TypeId },
    /// The address of a counted hash table of texts (or integers, `table
    /// of X by integer`) to items in place.
    Table { item: TypeId, keys: Keys },
    /// `T, optional`, in the room of `T` where it can be (a niche).
    Optional { inner: TypeId, niche: Niche },
    /// A declared or structural record: its fields in place, or the
    /// address of a counted block holding them.
    Record { body: Body, boxed: bool },
    /// A choice with fields: the address of a counted block holding the
    /// option, then the option's fields and its `extra` word; or, kept in
    /// place ([`Variant::in_place`]), the option word, the `extra` word and
    /// the option's fields themselves.
    Variant(Variant),
}

/// [`Kind::Number`]: a whole number (`i64` at 8).
pub const NUMBER_WHOLE: u8 = 0;
/// [`Kind::Number`]: a number with a fraction (`f64` at 8).
pub const NUMBER_FRACTION: u8 = 1;
/// The tag of `missing` in `number, optional`.
pub const NUMBER_MISSING: u8 = 2;
/// The byte of `missing` in `yes/no, optional`.
pub const YES_NO_MISSING: u8 = 2;

/// How `T, optional` tells `missing` from a `T` (spec/typed.md §3.4).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Niche {
    /// `T` holds `missing` itself (`dyn`, `missing`, an optional value).
    Same,
    /// The word at 0 is null (a list, table, boxed record, choice with
    /// fields, or a choice).
    Null,
    /// The text's [`crate::value::TEXT_DATA_AT`] word is 1, which no text
    /// has.
    Text,
    /// The byte at 0 is this value, which no `T` has (`yes/no`, `number`).
    Byte(u8),
    /// No room in `T`: a byte at `flag` (1 for `missing`), and the `T` at
    /// `at` (`integer`: flag word first; a record in place: flag byte
    /// after its fields).
    Flag { flag: usize, at: usize },
}

/// A place in a value that holds something counted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ptr {
    /// A [`Text`] at this offset (its shared string, if any; `missing`
    /// holds none).
    Text(usize),
    /// A `Value`.
    Dyn(usize),
    /// The address of a counted block of a list, table, boxed record or
    /// choice with fields of this type; null for `missing`.
    Block(usize, TypeId),
    /// A choice's word: the block of an answer outside the list, if it is
    /// one.
    Choice(usize),
    /// The `extra` word of a record: the block of its extra fields, or
    /// null.
    Extra(usize),
    /// A record kept in place inside `T, optional`: the pointers of
    /// `inner` at `at`, when the byte at `flag` says it is there.
    Guarded {
        flag: usize,
        at: usize,
        inner: TypeId,
    },
}

/// The fields of a record (or of one option of a choice with fields), at
/// fixed offsets: ordered by alignment, then as declared (spec/typed.md
/// §3.5). After them, the `extra` word (none for a closed record type,
/// §6.35), then one bit for each optional field, set when the field is
/// left out (as opposed to there and `missing`: today's records tell the
/// two apart, in their JSON and in `is`).
pub struct Body {
    /// In declaration order (the order of the type table).
    pub fields: Box<[Field]>,
    /// The fields' numbers in the order of their names (the order
    /// `ToDyn` gives them in).
    pub by_name: Box<[u32]>,
    /// Where the `extra` word is; `None` for a record type no value of
    /// which ever holds fields it does not declare (closed, spec/typed.md
    /// §6.35): it has no such word.
    pub extra: Option<usize>,
    /// The first byte of the bits of the optional fields.
    pub absent: usize,
    pub size: usize,
    /// The bytes of the fields themselves (what [`IN_PLACE_BYTES`] limits).
    pub field_bytes: usize,
    /// Relative to the start of the body.
    pub pointers: Box<[Ptr]>,
    /// Where a field is found by its name ([`Body::field`]): made the
    /// first time a field is looked up so (spec/typed.md §6.52).
    index: std::sync::OnceLock<HashMap<Box<str>, u32, NameHash>>,
}

#[derive(Debug)]
pub struct Field {
    pub name: Name,
    /// Its type: `T, optional` for an optional field.
    pub ty: TypeId,
    pub offset: usize,
    /// For an optional field, the number of its bit.
    pub bit: Option<u32>,
    /// What its type is, when it is made a `Value` from its bytes alone
    /// (an integer, yes/no or a text), so that `ToDyn` need not look at
    /// its type's layout.
    pub direct: Direct,
}

/// [`Field::direct`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direct {
    Integer,
    YesNo,
    Text,
    /// Anything else: its type's layout says.
    No,
}

/// Without the index, which is made when first needed (and says nothing
/// the fields do not).
impl std::fmt::Debug for Body {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Body")
            .field("fields", &self.fields)
            .field("by_name", &self.by_name)
            .field("extra", &self.extra)
            .field("absent", &self.absent)
            .field("size", &self.size)
            .field("field_bytes", &self.field_bytes)
            .field("pointers", &self.pointers)
            .finish()
    }
}

impl Body {
    pub fn field(&self, name: &str) -> Option<&Field> {
        self.index().get(name).map(|&i| &self.fields[i as usize])
    }

    /// Each field's number by its name.
    pub fn index(&self) -> &HashMap<Box<str>, u32, NameHash> {
        self.index.get_or_init(|| {
            self.fields
                .iter()
                .enumerate()
                .map(|(i, f)| (f.name.as_str().into(), i as u32))
                .collect()
        })
    }
}

/// [`Kind::Variant`].
#[derive(Debug)]
pub struct Variant {
    pub options: Box<[VariantOption]>,
    /// Kept in place (spec/typed.md §6.25): in the register, the list item
    /// or the field that holds it, as a record in place is, when no field
    /// of any option holds anything counted (integers, numbers, yes/no,
    /// optional or not) and each option's fields take at most
    /// [`VARIANT_IN_PLACE_BYTES`]. Its pointers are then the same for every
    /// option: the option word ([`Ptr::Choice`] at 0) and the `extra` word
    /// ([`Ptr::Extra`] at [`VARIANT_EXTRA`]). Each option's body is then
    /// the whole value: its fields from [`VARIANT_IN_PLACE_FIELDS`], its
    /// bits after them, its size the value's.
    pub in_place: bool,
}

impl Variant {
    /// The body of the value of this choice at `p`, and its option:
    /// `None` for an answer outside the list.
    ///
    /// # Safety
    ///
    /// `p` holds a value of the choice.
    #[inline]
    pub unsafe fn option_at(&self, p: *const u8) -> (*const u8, Option<usize>) {
        // SAFETY: as the caller promises: the option word in place, or the
        // address of the block.
        unsafe {
            if self.in_place {
                let w = (p as *const u64).read();
                return (p, (w & 1 == 1).then_some((w >> 1) as usize));
            }
            let base = (p as *const *const u8).read().add(mem::HEAD);
            let o = (base as *const u64).read();
            (base, (o != mem::OUTSIDE).then_some(o as usize))
        }
    }

    /// The word a value of option `o` holds where its option is: in the
    /// block, or in place.
    pub fn option_word(&self, o: u32) -> u64 {
        match self.in_place {
            true => (u64::from(o) << 1) | 1,
            false => u64::from(o),
        }
    }
}

#[derive(Debug)]
pub struct VariantOption {
    pub name: Text,
    /// Its fields, after the option word and the `extra` word
    /// ([`mem::VARIANT_FIELDS`]); a field every option has, with the same
    /// type, at the same offset in each.
    pub body: Body,
    /// For an option without fields: a block made once and never freed
    /// while the layouts live, given for every value of the option that
    /// has no extra fields (no allocation).
    pub fixed: Option<mem::Fixed>,
    /// Where the field `kind` goes among the fields in the order of their
    /// names ([`Body::by_name`]): how many of them come before it. `None`
    /// when the option has a field of that name itself.
    pub kind_at: Option<u32>,
}

/// The hasher of [`Body::index`]: names of fields are short and come from
/// the program, so a fast hash (FNV-1a over 8 bytes at a time) serves.
pub type NameHash = std::hash::BuildHasherDefault<NameHasher>;

#[derive(Default)]
pub struct NameHasher(u64);

impl std::hash::Hasher for NameHasher {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        let mut h = self.0 ^ 0xcbf2_9ce4_8422_2325;
        let (words, rest) = bytes.as_chunks::<8>();
        for c in words {
            let w = u64::from_le_bytes(*c);
            h = (h ^ w).wrapping_mul(0x0100_0000_01b3).rotate_left(29);
        }
        for &b in rest {
            h = (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
        }
        self.0 = h;
    }
}

/// The layouts of the types of one [`Types`] table, by [`TypeId`].
pub struct Layouts {
    table: Vec<Layout>,
    /// Which record types are closed (spec/typed.md §6.35), by [`TypeId`]:
    /// empty when none is.
    closed: Box<[bool]>,
}

// SAFETY: the layouts hold blocks of options without fields (`Fixed`),
// made once with them, immortal and never changed; everything else is
// plain data. So they may be shared by the threads that make values of
// them (`Runtime::adopt_ahead`) and the runs of the typed program.
unsafe impl Send for Layouts {}
// SAFETY: as above.
unsafe impl Sync for Layouts {}

impl std::fmt::Debug for Layouts {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.debug_struct("Layouts")
            .field("types", &self.table.len())
            .finish()
    }
}

impl Layouts {
    /// The layout of every type of `types`, every record type open (with
    /// its `extra` word).
    pub fn new(types: &Types) -> Layouts {
        Layouts::with_closed(types, &[])
    }

    /// The layout of every type of `types`; the record types `closed` says
    /// (by [`TypeId`]; missing ones are open) closed: without an `extra`
    /// word (spec/typed.md §6.35). Which types may be closed is the
    /// whole program's to say (`tir::closed`).
    pub fn with_closed(types: &Types, closed: &[bool]) -> Layouts {
        let closed: Box<[bool]> = match closed.iter().any(|&c| c) {
            true => (0..types.len())
                .map(|i| {
                    closed.get(i).copied().unwrap_or(false) && is_record(types, TypeId(i as u32))
                })
                .collect(),
            false => Box::new([]),
        };
        let mut b = Builder {
            types,
            closed: &closed,
            boxed: HashMap::new(),
            cyclic: HashMap::new(),
            size: HashMap::new(),
            variant_in_place: HashMap::new(),
            body_pointers: HashMap::new(),
        };
        let table = (0..types.len())
            .map(|i| b.layout(TypeId(i as u32)))
            .collect();
        Layouts { table, closed }
    }

    /// Whether record type `t` is closed (spec/typed.md §6.35).
    pub fn is_closed(&self, t: TypeId) -> bool {
        self.closed.get(t.0 as usize).copied().unwrap_or(false)
    }

    /// Which record types are closed, by [`TypeId`]: empty when none is.
    pub fn closed(&self) -> &[bool] {
        &self.closed
    }

    #[inline(always)]
    pub fn get(&self, t: TypeId) -> &Layout {
        &self.table[t.0 as usize]
    }

    pub fn len(&self) -> usize {
        self.table.len()
    }

    pub fn is_empty(&self) -> bool {
        self.table.is_empty()
    }
}

/// A short description of a layout, for dumps and tests: `size/align`,
/// how it is kept, and where its counted pointers are.
pub fn describe(l: &Layout) -> String {
    let how = match &l.kind {
        Kind::Record { boxed: true, .. } => "boxed",
        Kind::Record { boxed: false, .. } => "in place",
        Kind::Variant(v) if v.in_place => "in place",
        Kind::Optional { niche, .. } => match niche {
            Niche::Same => "same",
            Niche::Null => "null",
            Niche::Text => "text niche",
            Niche::Byte(_) => "byte niche",
            Niche::Flag { .. } => "flag",
        },
        _ => "",
    };
    format!("{}/{} {how} {:?}", l.size, l.align, l.pointers)
}

/// `n` rounded up to a multiple of `align`.
pub(crate) fn round_up(n: usize, align: usize) -> usize {
    n.div_ceil(align) * align
}

struct Builder<'t> {
    types: &'t Types,
    /// [`Layouts::closed`].
    closed: &'t [bool],
    /// Whether each record type is boxed.
    boxed: HashMap<TypeId, bool>,
    /// Whether each record type holds itself through records in place.
    cyclic: HashMap<TypeId, bool>,
    /// The size and alignment of each type, as worked out.
    size: HashMap<TypeId, (usize, usize)>,
    /// Whether each choice with fields is kept in place.
    variant_in_place: HashMap<TypeId, bool>,
    /// The pointers of the body of each record type kept in place, from
    /// its start: what a value that holds it in place holds, moved.
    body_pointers: HashMap<TypeId, std::rc::Rc<[Ptr]>>,
}

/// The fields of a record type: name, type, optional.
fn fields_of(types: &Types, t: TypeId) -> Cow<'_, [FieldType]> {
    match types.get(t) {
        Type::Record { .. } | Type::Builtin(_) => {
            Cow::Borrowed(types.fields(t).unwrap_or_default())
        }
        Type::Structural(f) => Cow::Owned(
            f.iter()
                .map(|(n, t)| (n.clone(), *t, matches!(types.get(*t), Type::Optional(_))))
                .collect(),
        ),
        _ => Cow::Borrowed(&[]),
    }
}

fn is_record(types: &Types, t: TypeId) -> bool {
    matches!(
        types.get(t),
        Type::Record { .. } | Type::Builtin(_) | Type::Structural(_)
    )
}

/// Whether `t` is a choice with fields.
fn is_variant(types: &Types, t: TypeId) -> bool {
    matches!(types.get(t), Type::Choice { .. } | Type::Outcome(_)) && types.variant(t).is_some()
}

/// Whether a value of `t` never holds anything counted: an integer, a
/// number, yes/no, `missing`, `nothing`, or one of those, optional.
fn holds_nothing(types: &Types, t: TypeId) -> bool {
    match types.get(t) {
        Type::Integer | Type::Number | Type::YesNo | Type::Missing | Type::Nothing => true,
        Type::Optional(i) => holds_nothing(types, *i),
        _ => false,
    }
}

impl Builder<'_> {
    /// The records a value of `t` holds in place: `t` itself if it is a
    /// record, or the record of `t, optional`.
    fn in_place_record(&self, t: TypeId) -> Option<TypeId> {
        match self.types.get(t) {
            Type::Record { .. } | Type::Builtin(_) | Type::Structural(_) => Some(t),
            Type::Optional(i) => self.in_place_record(*i),
            _ => None,
        }
    }

    /// Whether record `r` can reach itself through records held in place.
    fn cyclic(&mut self, r: TypeId) -> bool {
        if let Some(&c) = self.cyclic.get(&r) {
            return c;
        }
        let mut seen = vec![];
        let mut todo: Vec<TypeId> = self.children(r);
        let mut found = false;
        while let Some(s) = todo.pop() {
            if s == r {
                found = true;
                break;
            }
            if seen.contains(&s) {
                continue;
            }
            seen.push(s);
            todo.extend(self.children(s));
        }
        self.cyclic.insert(r, found);
        found
    }

    /// The records held in place by the fields of record `r`.
    fn children(&self, r: TypeId) -> Vec<TypeId> {
        fields_of(self.types, r)
            .iter()
            .filter_map(|(_, t, _)| self.in_place_record(*t))
            .collect()
    }

    /// Whether record `r` is boxed: it holds itself in place, or its
    /// fields take more than [`IN_PLACE_BYTES`].
    fn boxed(&mut self, r: TypeId) -> bool {
        if let Some(&b) = self.boxed.get(&r) {
            return b;
        }
        let b = self.cyclic(r) || {
            let fields = fields_of(self.types, r);
            let (_, bytes) = self.place(&fields, 0);
            bytes > IN_PLACE_BYTES
        };
        self.boxed.insert(r, b);
        b
    }

    /// Whether choice with fields `t` is kept in place
    /// ([`Variant::in_place`]).
    fn variant_in_place(&mut self, t: TypeId) -> bool {
        if let Some(&k) = self.variant_in_place.get(&t) {
            return k;
        }
        let types = self.types;
        let options = types.variant(t).unwrap_or_default();
        let k = !options.is_empty()
            && options.iter().all(|(_, fields)| {
                fields.iter().all(|f| holds_nothing(self.types, f.1))
                    && self.place(fields, 0).1 <= VARIANT_IN_PLACE_BYTES
            });
        self.variant_in_place.insert(t, k);
        k
    }

    /// The size of a value of choice with fields `t` kept in place: that
    /// of its largest option's body.
    fn variant_size(&mut self, t: TypeId) -> usize {
        self.option_bodies(t, true)
            .iter()
            .map(|b| b.size)
            .max()
            .unwrap_or(VARIANT_IN_PLACE_FIELDS)
    }

    /// The size and alignment of a value of `t`.
    fn size(&mut self, t: TypeId) -> (usize, usize) {
        if let Some(&s) = self.size.get(&t) {
            return s;
        }
        let types = self.types;
        let s = match types.get(t) {
            Type::Integer => (8, 8),
            Type::Number => (16, 8),
            Type::YesNo => (1, 1),
            Type::Text | Type::Bytes => (24, 8),
            Type::Missing | Type::Nothing => (0, 1),
            Type::Dyn => (std::mem::size_of::<crate::value::Value>(), 8),
            Type::List(_) | Type::Table(..) => (8, 8),
            Type::Choice { .. } | Type::Outcome(_)
                if is_variant(self.types, t) && self.variant_in_place(t) =>
            {
                (self.variant_size(t), 8)
            }
            Type::Choice { .. } | Type::Outcome(_) => (8, 8),
            Type::Record { .. } | Type::Builtin(_) | Type::Structural(_) => {
                if self.boxed(t) {
                    (8, 8)
                } else {
                    (self.body_size(t, 0), 8)
                }
            }
            &Type::Optional(i) => match self.niche(i) {
                Niche::Flag { flag, at } => {
                    let (size, align) = self.size(i);
                    (round_up((flag + 1).max(at + size), align), align)
                }
                _ => self.size(i),
            },
        };
        self.size.insert(t, s);
        s
    }

    /// The size of the body of record `r`, its fields starting at `base`.
    fn body_size(&mut self, r: TypeId, base: usize) -> usize {
        let fields = fields_of(self.types, r);
        let (end, _) = self.place(&fields, base);
        let optional = fields.iter().filter(|f| f.2).count();
        let extra = if self.is_closed(r) { 0 } else { 8 };
        round_up(round_up(end, 8) + extra + optional.div_ceil(8), 8)
    }

    fn is_closed(&self, r: TypeId) -> bool {
        self.closed.get(r.0 as usize).copied().unwrap_or(false)
    }

    /// The offset of each field of `fields`, placed from `base` by
    /// alignment then as declared; and where they end, and how many bytes
    /// they take.
    fn place(&mut self, fields: &[FieldType], base: usize) -> (usize, usize) {
        let (end, _) = self.offsets(fields.iter().map(|f| f.1), base);
        (end, end - base)
    }

    /// [`Builder::place`], with the offset of each field (of each of the
    /// types `fields`, in order).
    fn offsets(
        &mut self,
        fields: impl ExactSizeIterator<Item = TypeId>,
        base: usize,
    ) -> (usize, Vec<usize>) {
        let n = fields.len();
        let sizes: Vec<(usize, usize)> = fields.map(|t| self.size(t)).collect();
        let mut order: Vec<usize> = (0..n).collect();
        order.sort_by_key(|&i| std::cmp::Reverse(sizes[i].1));
        let mut at = vec![0; n];
        let mut end = base;
        for i in order {
            let (size, align) = sizes[i];
            end = round_up(end, align);
            at[i] = end;
            end += size;
        }
        (end, at)
    }

    /// How `t, optional` tells `missing` apart.
    fn niche(&mut self, t: TypeId) -> Niche {
        match self.types.get(t) {
            Type::Dyn | Type::Missing | Type::Nothing | Type::Optional(_) => Niche::Same,
            Type::Choice { .. } | Type::Outcome(_)
                if is_variant(self.types, t) && self.variant_in_place(t) =>
            {
                // Kept in place: a flag byte after it, as a record in
                // place has (its `extra` word is not looked at when it is
                // `missing`).
                let (size, _) = self.size(t);
                Niche::Flag { flag: size, at: 0 }
            }
            Type::List(_) | Type::Table(..) | Type::Choice { .. } | Type::Outcome(_) => Niche::Null,
            Type::Text | Type::Bytes => Niche::Text,
            Type::YesNo => Niche::Byte(YES_NO_MISSING),
            Type::Number => Niche::Byte(NUMBER_MISSING),
            Type::Integer => Niche::Flag { flag: 0, at: 8 },
            Type::Record { .. } | Type::Builtin(_) | Type::Structural(_) => {
                if self.boxed(t) {
                    Niche::Null
                } else {
                    let (size, _) = self.size(t);
                    Niche::Flag { flag: size, at: 0 }
                }
            }
        }
    }

    /// The pointers of a value of `t` at offset `at`.
    fn pointers(&mut self, t: TypeId, at: usize, out: &mut Vec<Ptr>) {
        let types = self.types;
        match *types.get(t) {
            Type::Text | Type::Bytes => out.push(Ptr::Text(at)),
            Type::Dyn => out.push(Ptr::Dyn(at)),
            Type::List(_) | Type::Table(..) => out.push(Ptr::Block(at, t)),
            Type::Choice { .. } | Type::Outcome(_) if is_variant(self.types, t) => {
                if self.variant_in_place(t) {
                    out.push(Ptr::Choice(at));
                    out.push(Ptr::Extra(at + VARIANT_EXTRA));
                } else {
                    out.push(Ptr::Block(at, t));
                }
            }
            Type::Choice { .. } => out.push(Ptr::Choice(at)),
            // An outcome always has its options.
            Type::Outcome(_) => out.push(Ptr::Block(at, t)),
            Type::Record { .. } | Type::Builtin(_) | Type::Structural(_) => {
                if self.boxed(t) {
                    out.push(Ptr::Block(at, t));
                } else {
                    let body = match self.body_pointers.get(&t) {
                        Some(b) => b.clone(),
                        None => {
                            let b: std::rc::Rc<[Ptr]> = self.body(t, 0).pointers.into();
                            self.body_pointers.insert(t, b.clone());
                            b
                        }
                    };
                    out.extend(body.iter().map(|p| shift(*p, at)));
                }
            }
            Type::Optional(i) => match self.niche(i) {
                Niche::Flag { flag, at: inner } => {
                    let mut inside = vec![];
                    self.pointers(i, 0, &mut inside);
                    if !inside.is_empty() {
                        out.push(Ptr::Guarded {
                            flag: at + flag,
                            at: at + inner,
                            inner: i,
                        });
                    }
                }
                _ => self.pointers(i, at, out),
            },
            Type::Integer | Type::Number | Type::YesNo | Type::Missing | Type::Nothing => {}
        }
    }

    /// The body of record `r`, its fields from `base`.
    fn body(&mut self, r: TypeId, base: usize) -> Body {
        let fields = fields_of(self.types, r);
        let extra = match self.is_closed(r) {
            true => Extra::None,
            false => Extra::After,
        };
        self.body_of(&fields, base, &[], extra)
    }

    /// The body of `fields`, from `base`; the fields `first` (by number)
    /// placed first, at the offsets given; its `extra` word where `extra`
    /// says.
    fn body_of(
        &mut self,
        fields: &[FieldType],
        base: usize,
        first: &[(usize, usize)],
        extra: Extra,
    ) -> Body {
        let rest: Vec<usize> = (0..fields.len())
            .filter(|i| !first.iter().any(|(j, _)| j == i))
            .collect();
        let start = first
            .iter()
            .map(|&(j, at)| at + self.size(fields[j].1).0)
            .max()
            .unwrap_or(base);
        let (end, at) = self.offsets(rest.iter().map(|&i| fields[i].1), start);
        let mut offsets = vec![0; fields.len()];
        for &(j, a) in first {
            offsets[j] = a;
        }
        for (k, &i) in rest.iter().enumerate() {
            offsets[i] = at[k];
        }
        let (extra, absent) = match extra {
            Extra::At(x) => (Some(x), end),
            Extra::After => (Some(round_up(end, 8)), round_up(end, 8) + 8),
            Extra::None => (None, round_up(end, 8)),
        };
        let mut bits = 0u32;
        let mut out = Vec::with_capacity(fields.len());
        let mut pointers = vec![];
        for (i, (n, t, opt)) in fields.iter().enumerate() {
            self.pointers(*t, offsets[i], &mut pointers);
            let bit = opt.then(|| {
                bits += 1;
                bits - 1
            });
            let direct = match self.types.get(*t) {
                Type::Integer => Direct::Integer,
                Type::YesNo => Direct::YesNo,
                Type::Text => Direct::Text,
                _ => Direct::No,
            };
            out.push(Field {
                name: name(n),
                ty: *t,
                offset: offsets[i],
                bit,
                direct,
            });
        }
        if let Some(x) = extra {
            pointers.push(Ptr::Extra(x));
        }
        let size = round_up(absent + (bits as usize).div_ceil(8), 8);
        let mut by_name: Vec<u32> = (0..out.len() as u32).collect();
        by_name.sort_by(|a, b| {
            out[*a as usize]
                .name
                .as_str()
                .cmp(out[*b as usize].name.as_str())
        });
        Body {
            fields: out.into(),
            by_name: by_name.into(),
            extra,
            absent,
            size,
            field_bytes: end - base,
            pointers: pointers.into(),
            index: Default::default(),
        }
    }

    /// The options of choice with fields `t`: a field every option has,
    /// with the same type and both optional or not, at the same offset in
    /// each (spec/typed.md §3.7).
    fn variant(&mut self, t: TypeId) -> Variant {
        let in_place = self.variant_in_place(t);
        let types = self.types;
        let options = types.variant(t).unwrap_or_default();
        let bodies = self.option_bodies(t, in_place);
        // Kept in place: every option the size of the value, so that making
        // one writes (or zeroes) every byte of it.
        let size = bodies.iter().map(|b| b.size).max().unwrap_or(0);
        let options = options
            .iter()
            .zip(bodies)
            .enumerate()
            .map(|(k, ((n, fields), mut body))| {
                let fixed = match in_place {
                    true => {
                        body.size = size;
                        None
                    }
                    false => fields.is_empty().then(|| mem::Fixed::option(k, body.size)),
                };
                let kind_at = body.field("kind").is_none().then(|| {
                    body.by_name
                        .partition_point(|&i| body.fields[i as usize].name.as_str() < "kind")
                        as u32
                });
                VariantOption {
                    name: Text::from(n.as_str()),
                    body,
                    fixed,
                    kind_at,
                }
            })
            .collect();
        Variant { options, in_place }
    }

    /// The body of each option of choice with fields `t`, in place or in a
    /// block.
    fn option_bodies(&mut self, t: TypeId, in_place: bool) -> Vec<Body> {
        let types = self.types;
        let options = types.variant(t).unwrap_or_default();
        let shared: Vec<&FieldType> = match options.first() {
            Some((_, first)) => first
                .iter()
                .filter(|f| {
                    options
                        .iter()
                        .all(|(_, fs)| fs.iter().any(|g| g.0 == f.0 && g.1 == f.1 && g.2 == f.2))
                })
                .collect(),
            None => vec![],
        };
        let fields_at = match in_place {
            true => VARIANT_IN_PLACE_FIELDS,
            false => mem::VARIANT_FIELDS,
        };
        let (_, shared_at) = self.offsets(shared.iter().map(|f| f.1), fields_at);
        options
            .iter()
            .map(|(_, fields)| {
                let first: Vec<(usize, usize)> = shared
                    .iter()
                    .zip(&shared_at)
                    .map(|(s, at)| {
                        let j = fields
                            .iter()
                            .position(|f| f.0 == s.0)
                            .expect("a shared field");
                        (j, *at)
                    })
                    .collect();
                match in_place {
                    true => self.body_of(fields, fields_at, &first, Extra::At(VARIANT_EXTRA)),
                    false => self.body_of(fields, fields_at, &first, Extra::After),
                }
            })
            .collect()
    }

    fn layout(&mut self, t: TypeId) -> Layout {
        let (size, align) = self.size(t);
        let mut pointers = vec![];
        self.pointers(t, 0, &mut pointers);
        let types = self.types;
        let kind = match *types.get(t) {
            Type::Integer => Kind::Integer,
            Type::Number => Kind::Number,
            Type::YesNo => Kind::YesNo,
            Type::Text => Kind::Text,
            Type::Bytes => Kind::Bytes,
            Type::Missing | Type::Nothing => Kind::Unit,
            Type::Dyn => Kind::Dyn,
            Type::List(i) => Kind::List { item: i },
            Type::Table(i, keys) => Kind::Table { item: i, keys },
            Type::Optional(i) => Kind::Optional {
                inner: i,
                niche: self.niche(i),
            },
            Type::Record { .. } | Type::Builtin(_) | Type::Structural(_) => {
                let boxed = self.boxed(t);
                Kind::Record {
                    body: self.body(t, 0),
                    boxed,
                }
            }
            Type::Choice { .. } | Type::Outcome(_) if is_variant(self.types, t) => {
                Kind::Variant(self.variant(t))
            }
            Type::Outcome(_) => Kind::Variant(self.variant(t)),
            Type::Choice { ref options, .. } => Kind::Choice {
                options: options.iter().map(|o| Text::from(o.as_str())).collect(),
            },
        };
        debug_assert!(!is_record(self.types, t) || align == 8);
        Layout {
            size,
            align,
            kind,
            pointers: pointers.into(),
        }
    }
}

/// Where a body's `extra` word is ([`Builder::body_of`]).
#[derive(Clone, Copy)]
enum Extra {
    /// After the fields; the bits after it.
    After,
    /// At this offset (before the fields: an option of a choice kept in
    /// place); the bits right after the fields.
    At(usize),
    /// None (a closed record type); the bits after the fields.
    None,
}

/// `p`, moved `by` bytes on.
fn shift(p: Ptr, by: usize) -> Ptr {
    match p {
        Ptr::Text(a) => Ptr::Text(a + by),
        Ptr::Dyn(a) => Ptr::Dyn(a + by),
        Ptr::Block(a, t) => Ptr::Block(a + by, t),
        Ptr::Choice(a) => Ptr::Choice(a + by),
        Ptr::Extra(a) => Ptr::Extra(a + by),
        Ptr::Guarded { flag, at, inner } => Ptr::Guarded {
            flag: flag + by,
            at: at + by,
            inner,
        },
    }
}

/// The layouts of a program written as they are, for the program linked
/// into prom (spec/typed.md §6.51): read back by [`Layouts::read`] without
/// working anything out again from the types.
mod linked {
    use super::*;
    use crate::cache::bytes::{Reader, Writer};

    impl Layouts {
        /// Writes every layout as made ([`Layouts::read`] reads them).
        /// The browser playground only reads them (spec/typed.md §6.63).
        #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
        pub(crate) fn write(&self, out: &mut Writer) {
            // Every name (of a field, of an option) in one text first,
            // checked as UTF-8 once when read ([`Names`]); where a name is,
            // its length.
            let mut names = String::new();
            let w = &mut Writer::default();
            w.len(self.table.len());
            w.len(self.closed.len());
            for &c in self.closed.iter() {
                w.bool(c);
            }
            for l in &self.table {
                w.uint(l.size as u64);
                w.uint(l.align as u64);
                pointers(w, &l.pointers);
                match &l.kind {
                    Kind::Integer => w.u8(0),
                    Kind::Number => w.u8(1),
                    Kind::YesNo => w.u8(2),
                    Kind::Text => w.u8(3),
                    Kind::Bytes => w.u8(12),
                    Kind::Unit => w.u8(4),
                    Kind::Dyn => w.u8(5),
                    Kind::Choice { options } => {
                        w.u8(6);
                        w.len(options.len());
                        for o in options.iter() {
                            name(w, &mut names, o.as_str());
                        }
                    }
                    Kind::List { item } => {
                        w.u8(7);
                        w.uint(item.0.into());
                    }
                    Kind::Table { item, keys } => {
                        w.u8(match keys {
                            Keys::Text => 8,
                            Keys::Integer => 13,
                        });
                        w.uint(item.0.into());
                    }
                    Kind::Optional { inner, niche } => {
                        w.u8(9);
                        w.uint(inner.0.into());
                        match *niche {
                            Niche::Same => w.u8(0),
                            Niche::Null => w.u8(1),
                            Niche::Text => w.u8(2),
                            Niche::Byte(b) => {
                                w.u8(3);
                                w.u8(b);
                            }
                            Niche::Flag { flag, at } => {
                                w.u8(4);
                                w.uint(flag as u64);
                                w.uint(at as u64);
                            }
                        }
                    }
                    Kind::Record { body: b, boxed } => {
                        w.u8(10);
                        w.bool(*boxed);
                        body(w, &mut names, b);
                    }
                    Kind::Variant(v) => {
                        w.u8(11);
                        w.bool(v.in_place);
                        w.len(v.options.len());
                        for o in v.options.iter() {
                            name(w, &mut names, o.name.as_str());
                            body(w, &mut names, &o.body);
                            w.bool(o.fixed.is_some());
                            match o.kind_at {
                                None => w.u8(0),
                                Some(k) => {
                                    w.u8(1);
                                    w.uint(k.into());
                                }
                            }
                        }
                    }
                }
            }
            out.str(&names);
            out.buf.extend_from_slice(&w.buf);
        }

        /// The layouts [`Layouts::write`] wrote: the same, field for field,
        /// as those made from the types (each option without fields of a
        /// choice with fields gets its block made anew). `None` when the
        /// bytes are not that.
        pub(crate) fn read(r: &mut Reader<'static>) -> Option<Layouts> {
            let names = &mut Names {
                all: r.str()?,
                at: 0,
            };
            let n = r.len()?;
            let nc = r.len()?;
            let mut closed = Vec::with_capacity(nc);
            for _ in 0..nc {
                closed.push(r.bool()?);
            }
            let ty = |r: &mut Reader| -> Option<TypeId> {
                let t = r.u32()?;
                ((t as usize) < n).then_some(TypeId(t))
            };
            let mut table = Vec::with_capacity(n);
            for _ in 0..n {
                let size = r.uint()? as usize;
                let align = r.uint()? as usize;
                let pointers = read_pointers(r, n)?;
                let kind = match r.u8()? {
                    0 => Kind::Integer,
                    1 => Kind::Number,
                    2 => Kind::YesNo,
                    3 => Kind::Text,
                    12 => Kind::Bytes,
                    4 => Kind::Unit,
                    5 => Kind::Dyn,
                    6 => {
                        let k = r.len()?;
                        let mut options = Vec::with_capacity(k);
                        for _ in 0..k {
                            options.push(Text::from(names.next(r)?));
                        }
                        Kind::Choice {
                            options: options.into(),
                        }
                    }
                    7 => Kind::List { item: ty(r)? },
                    8 => Kind::Table {
                        item: ty(r)?,
                        keys: Keys::Text,
                    },
                    13 => Kind::Table {
                        item: ty(r)?,
                        keys: Keys::Integer,
                    },
                    9 => {
                        let inner = ty(r)?;
                        let niche = match r.u8()? {
                            0 => Niche::Same,
                            1 => Niche::Null,
                            2 => Niche::Text,
                            3 => Niche::Byte(r.u8()?),
                            4 => Niche::Flag {
                                flag: r.uint()? as usize,
                                at: r.uint()? as usize,
                            },
                            _ => return None,
                        };
                        Kind::Optional { inner, niche }
                    }
                    10 => {
                        let boxed = r.bool()?;
                        Kind::Record {
                            body: read_body(r, names, n)?,
                            boxed,
                        }
                    }
                    11 => {
                        let in_place = r.bool()?;
                        let k = r.len()?;
                        let mut options = Vec::with_capacity(k);
                        for i in 0..k {
                            let name = Text::from(names.next(r)?);
                            let body = read_body(r, names, n)?;
                            // The block is made with the size of the body
                            // as `Builder::variant` makes it: never kept in
                            // place, so as written.
                            let fixed = match r.bool()? {
                                true if !in_place => Some(mem::Fixed::option(i, body.size)),
                                true => return None,
                                false => None,
                            };
                            let kind_at = match r.u8()? {
                                0 => None,
                                1 => Some(r.u32()?),
                                _ => return None,
                            };
                            options.push(VariantOption {
                                name,
                                body,
                                fixed,
                                kind_at,
                            });
                        }
                        Kind::Variant(Variant {
                            options: options.into(),
                            in_place,
                        })
                    }
                    _ => return None,
                };
                table.push(Layout {
                    size,
                    align,
                    kind,
                    pointers,
                });
            }
            // Every name is some layout's.
            (names.at == names.all.len()).then(|| Layouts {
                table,
                closed: closed.into(),
            })
        }
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    fn pointers(w: &mut Writer, ps: &[Ptr]) {
        w.len(ps.len());
        for p in ps {
            match *p {
                Ptr::Text(a) => {
                    w.u8(0);
                    w.uint(a as u64);
                }
                Ptr::Dyn(a) => {
                    w.u8(1);
                    w.uint(a as u64);
                }
                Ptr::Block(a, t) => {
                    w.u8(2);
                    w.uint(a as u64);
                    w.uint(t.0.into());
                }
                Ptr::Choice(a) => {
                    w.u8(3);
                    w.uint(a as u64);
                }
                Ptr::Extra(a) => {
                    w.u8(4);
                    w.uint(a as u64);
                }
                Ptr::Guarded { flag, at, inner } => {
                    w.u8(5);
                    w.uint(flag as u64);
                    w.uint(at as u64);
                    w.uint(inner.0.into());
                }
            }
        }
    }

    fn read_pointers(r: &mut Reader, types: usize) -> Option<Box<[Ptr]>> {
        let k = r.len()?;
        let mut out = Vec::with_capacity(k);
        let at = |r: &mut Reader| Some(r.uint()? as usize);
        let ty = |r: &mut Reader| -> Option<TypeId> {
            let t = r.u32()?;
            ((t as usize) < types).then_some(TypeId(t))
        };
        for _ in 0..k {
            out.push(match r.u8()? {
                0 => Ptr::Text(at(r)?),
                1 => Ptr::Dyn(at(r)?),
                2 => Ptr::Block(at(r)?, ty(r)?),
                3 => Ptr::Choice(at(r)?),
                4 => Ptr::Extra(at(r)?),
                5 => Ptr::Guarded {
                    flag: at(r)?,
                    at: at(r)?,
                    inner: ty(r)?,
                },
                _ => return None,
            });
        }
        Some(out.into())
    }

    /// Name `s` written where it is: its length in `w`, its text in
    /// `names` ([`Layouts::write`]).
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    fn name(w: &mut Writer, names: &mut String, s: &str) {
        w.len(s.len());
        names.push_str(s);
    }

    /// The names of the layouts read ([`Layouts::write`]), one after the
    /// other, checked as UTF-8 once, and how far they are read.
    struct Names {
        all: &'static str,
        at: usize,
    }

    impl Names {
        /// The next name, its length read at `r`; `None` past the end, or
        /// where a character does not end.
        fn next(&mut self, r: &mut Reader) -> Option<&'static str> {
            let n = usize::try_from(r.uint()?).ok()?;
            let s = self.all.get(self.at..self.at.checked_add(n)?)?;
            self.at += n;
            Some(s)
        }
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    fn body(w: &mut Writer, names: &mut String, b: &Body) {
        w.len(b.fields.len());
        for f in b.fields.iter() {
            name(w, names, f.name.as_str());
            w.uint(f.ty.0.into());
            w.uint(f.offset as u64);
            match f.bit {
                None => w.u8(0),
                Some(k) => {
                    w.u8(1);
                    w.uint(k.into());
                }
            }
            w.u8(match f.direct {
                Direct::Integer => 0,
                Direct::YesNo => 1,
                Direct::Text => 2,
                Direct::No => 3,
            });
        }
        for &i in b.by_name.iter() {
            w.uint(i.into());
        }
        match b.extra {
            None => w.u8(0),
            Some(x) => {
                w.u8(1);
                w.uint(x as u64);
            }
        }
        w.uint(b.absent as u64);
        w.uint(b.size as u64);
        w.uint(b.field_bytes as u64);
        pointers(w, &b.pointers);
    }

    fn read_body(r: &mut Reader<'static>, names: &mut Names, types: usize) -> Option<Body> {
        let k = r.len()?;
        let mut fields = Vec::with_capacity(k);
        for _ in 0..k {
            let n = names.next(r)?;
            let ty = r.u32()?;
            if ty as usize >= types {
                return None;
            }
            let offset = r.uint()? as usize;
            let bit = match r.u8()? {
                0 => None,
                1 => Some(r.u32()?),
                _ => return None,
            };
            let direct = match r.u8()? {
                0 => Direct::Integer,
                1 => Direct::YesNo,
                2 => Direct::Text,
                3 => Direct::No,
                _ => return None,
            };
            fields.push(Field {
                // A name of the binary: kept as it is (spec/typed.md §6.53).
                name: crate::value::name_in_binary(n),
                ty: TypeId(ty),
                offset,
                bit,
                direct,
            });
        }
        let mut by_name = Vec::with_capacity(k);
        for _ in 0..k {
            let i = r.u32()?;
            if i as usize >= k {
                return None;
            }
            by_name.push(i);
        }
        let extra = match r.u8()? {
            0 => None,
            1 => Some(r.uint()? as usize),
            _ => return None,
        };
        Some(Body {
            fields: fields.into(),
            by_name: by_name.into(),
            extra,
            absent: r.uint()? as usize,
            size: r.uint()? as usize,
            field_bytes: r.uint()? as usize,
            pointers: read_pointers(r, types)?,
            index: Default::default(),
        })
    }
}
