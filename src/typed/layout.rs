//! The layout of every type of a project (spec/typed.md §3), worked out
//! once from the type table ([`Types`]).

use super::mem;
use crate::types::{Type, TypeId, Types};
use crate::value::{Name, Text, name};
use std::collections::HashMap;

/// The most bytes of fields a record kept in place may have (8 words,
/// spec/typed.md §3.5); its `extra` word and the bits of its optional
/// fields come on top.
pub const IN_PLACE_BYTES: usize = 64;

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
    /// The address of a counted hash table of texts to items in place.
    Table { item: TypeId },
    /// `T, optional`, in the room of `T` where it can be (a niche).
    Optional { inner: TypeId, niche: Niche },
    /// A declared or structural record: its fields in place, or the
    /// address of a counted block holding them.
    Record { body: Body, boxed: bool },
    /// A choice with fields: the address of a counted block holding the
    /// option, the `extra` word, then the option's fields.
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
/// §3.5). After them, the `extra` word, then one bit for each optional
/// field, set when the field is left out (as opposed to there and
/// `missing`: today's records tell the two apart, in their JSON and in
/// `is`).
#[derive(Debug)]
pub struct Body {
    /// In declaration order (the order of the type table).
    pub fields: Box<[Field]>,
    /// The fields' numbers in the order of their names (the order
    /// `ToDyn` gives them in).
    pub by_name: Box<[u32]>,
    pub extra: usize,
    /// The first byte of the bits of the optional fields.
    pub absent: usize,
    pub size: usize,
    /// The bytes of the fields themselves (what [`IN_PLACE_BYTES`] limits).
    pub field_bytes: usize,
    /// Relative to the start of the body.
    pub pointers: Box<[Ptr]>,
    /// Where a field is found by its name.
    pub index: HashMap<Box<str>, u32, NameHash>,
}

#[derive(Debug)]
pub struct Field {
    pub name: Name,
    /// Its type: `T, optional` for an optional field.
    pub ty: TypeId,
    pub offset: usize,
    /// For an optional field, the number of its bit.
    pub bit: Option<u32>,
}

impl Body {
    pub fn field(&self, name: &str) -> Option<&Field> {
        self.index.get(name).map(|&i| &self.fields[i as usize])
    }
}

/// [`Kind::Variant`].
#[derive(Debug)]
pub struct Variant {
    pub options: Box<[VariantOption]>,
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
    /// The layout of every type of `types`.
    pub fn new(types: &Types) -> Layouts {
        let mut b = Builder {
            types,
            boxed: HashMap::new(),
            cyclic: HashMap::new(),
            size: HashMap::new(),
        };
        let table = (0..types.len())
            .map(|i| b.layout(TypeId(i as u32)))
            .collect();
        Layouts { table }
    }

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
    /// Whether each record type is boxed.
    boxed: HashMap<TypeId, bool>,
    /// Whether each record type holds itself through records in place.
    cyclic: HashMap<TypeId, bool>,
    /// The size and alignment of each type, as worked out.
    size: HashMap<TypeId, (usize, usize)>,
}

/// The fields of a record type: name, type, optional.
fn fields_of(types: &Types, t: TypeId) -> Vec<(String, TypeId, bool)> {
    match types.get(t) {
        Type::Record { .. } => types.fields(t).map(|f| f.to_vec()).unwrap_or_default(),
        Type::Structural(f) => f
            .iter()
            .map(|(n, t)| (n.clone(), *t, matches!(types.get(*t), Type::Optional(_))))
            .collect(),
        _ => vec![],
    }
}

fn is_record(types: &Types, t: TypeId) -> bool {
    matches!(types.get(t), Type::Record { .. } | Type::Structural(_))
}

/// Whether `t` is a choice with fields.
fn is_variant(types: &Types, t: TypeId) -> bool {
    matches!(types.get(t), Type::Choice { .. }) && types.variant(t).is_some()
}

impl Builder<'_> {
    /// The records a value of `t` holds in place: `t` itself if it is a
    /// record, or the record of `t, optional`.
    fn in_place_record(&self, t: TypeId) -> Option<TypeId> {
        match self.types.get(t) {
            Type::Record { .. } | Type::Structural(_) => Some(t),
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

    /// The size and alignment of a value of `t`.
    fn size(&mut self, t: TypeId) -> (usize, usize) {
        if let Some(&s) = self.size.get(&t) {
            return s;
        }
        let s = match self.types.get(t).clone() {
            Type::Integer => (8, 8),
            Type::Number => (16, 8),
            Type::YesNo => (1, 1),
            Type::Text => (24, 8),
            Type::Missing | Type::Nothing => (0, 1),
            Type::Dyn => (std::mem::size_of::<crate::value::Value>(), 8),
            Type::List(_) | Type::Table(_) => (8, 8),
            Type::Choice { .. } => (8, 8),
            Type::Record { .. } | Type::Structural(_) => {
                if self.boxed(t) {
                    (8, 8)
                } else {
                    (self.body_size(t, 0), 8)
                }
            }
            Type::Optional(i) => match self.niche(i) {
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
        round_up(round_up(end, 8) + 8 + optional.div_ceil(8), 8)
    }

    /// The offset of each field of `fields`, placed from `base` by
    /// alignment then as declared; and where they end, and how many bytes
    /// they take.
    fn place(&mut self, fields: &[(String, TypeId, bool)], base: usize) -> (usize, usize) {
        let (end, _) = self.offsets(fields, base);
        (end, end - base)
    }

    fn offsets(&mut self, fields: &[(String, TypeId, bool)], base: usize) -> (usize, Vec<usize>) {
        let sizes: Vec<(usize, usize)> = fields.iter().map(|f| self.size(f.1)).collect();
        let mut order: Vec<usize> = (0..fields.len()).collect();
        order.sort_by_key(|&i| std::cmp::Reverse(sizes[i].1));
        let mut at = vec![0; fields.len()];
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
            Type::List(_) | Type::Table(_) | Type::Choice { .. } => Niche::Null,
            Type::Text => Niche::Text,
            Type::YesNo => Niche::Byte(YES_NO_MISSING),
            Type::Number => Niche::Byte(NUMBER_MISSING),
            Type::Integer => Niche::Flag { flag: 0, at: 8 },
            Type::Record { .. } | Type::Structural(_) => {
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
        match self.types.get(t).clone() {
            Type::Text => out.push(Ptr::Text(at)),
            Type::Dyn => out.push(Ptr::Dyn(at)),
            Type::List(_) | Type::Table(_) => out.push(Ptr::Block(at, t)),
            Type::Choice { .. } if is_variant(self.types, t) => out.push(Ptr::Block(at, t)),
            Type::Choice { .. } => out.push(Ptr::Choice(at)),
            Type::Record { .. } | Type::Structural(_) => {
                if self.boxed(t) {
                    out.push(Ptr::Block(at, t));
                } else {
                    let body = self.body(t, 0);
                    out.extend(body.pointers.iter().map(|p| shift(*p, at)));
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
        self.body_of(&fields, base, &[])
    }

    /// The body of `fields`, from `base`; the fields `first` (by number)
    /// placed first, at the offsets given.
    fn body_of(
        &mut self,
        fields: &[(String, TypeId, bool)],
        base: usize,
        first: &[(usize, usize)],
    ) -> Body {
        let rest: Vec<usize> = (0..fields.len())
            .filter(|i| !first.iter().any(|(j, _)| j == i))
            .collect();
        let start = first
            .iter()
            .map(|&(j, at)| at + self.size(fields[j].1).0)
            .max()
            .unwrap_or(base);
        let picked: Vec<(String, TypeId, bool)> = rest.iter().map(|&i| fields[i].clone()).collect();
        let (end, at) = self.offsets(&picked, start);
        let mut offsets = vec![0; fields.len()];
        for &(j, a) in first {
            offsets[j] = a;
        }
        for (k, &i) in rest.iter().enumerate() {
            offsets[i] = at[k];
        }
        let extra = round_up(end, 8);
        let absent = extra + 8;
        let mut bits = 0u32;
        let mut out = Vec::with_capacity(fields.len());
        let mut pointers = vec![];
        for (i, (n, t, opt)) in fields.iter().enumerate() {
            self.pointers(*t, offsets[i], &mut pointers);
            let bit = opt.then(|| {
                bits += 1;
                bits - 1
            });
            out.push(Field {
                name: name(n),
                ty: *t,
                offset: offsets[i],
                bit,
            });
        }
        pointers.push(Ptr::Extra(extra));
        let size = round_up(absent + (bits as usize).div_ceil(8), 8);
        let mut by_name: Vec<u32> = (0..out.len() as u32).collect();
        by_name.sort_by(|a, b| {
            out[*a as usize]
                .name
                .as_str()
                .cmp(out[*b as usize].name.as_str())
        });
        let index = out
            .iter()
            .enumerate()
            .map(|(i, f)| (f.name.as_str().into(), i as u32))
            .collect();
        Body {
            fields: out.into(),
            by_name: by_name.into(),
            extra,
            absent,
            size,
            field_bytes: end - base,
            pointers: pointers.into(),
            index,
        }
    }

    /// The options of choice with fields `t`: a field every option has,
    /// with the same type and both optional or not, at the same offset in
    /// each (spec/typed.md §3.7).
    fn variant(&mut self, t: TypeId) -> Variant {
        let options = self
            .types
            .variant(t)
            .map(|o| o.to_vec())
            .unwrap_or_default();
        let shared: Vec<(String, TypeId, bool)> = match options.first() {
            Some((_, first)) => first
                .iter()
                .filter(|f| {
                    options
                        .iter()
                        .all(|(_, fs)| fs.iter().any(|g| g.0 == f.0 && g.1 == f.1 && g.2 == f.2))
                })
                .cloned()
                .collect(),
            None => vec![],
        };
        let (_, shared_at) = self.offsets(&shared, mem::VARIANT_FIELDS);
        let options = options
            .iter()
            .enumerate()
            .map(|(k, (n, fields))| {
                let fields = fields.to_vec();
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
                let body = self.body_of(&fields, mem::VARIANT_FIELDS, &first);
                let fixed = fields.is_empty().then(|| mem::Fixed::option(k, body.size));
                VariantOption {
                    name: Text::from(n.as_str()),
                    body,
                    fixed,
                }
            })
            .collect();
        Variant { options }
    }

    fn layout(&mut self, t: TypeId) -> Layout {
        let (size, align) = self.size(t);
        let mut pointers = vec![];
        self.pointers(t, 0, &mut pointers);
        let kind = match self.types.get(t).clone() {
            Type::Integer => Kind::Integer,
            Type::Number => Kind::Number,
            Type::YesNo => Kind::YesNo,
            Type::Text => Kind::Text,
            Type::Missing | Type::Nothing => Kind::Unit,
            Type::Dyn => Kind::Dyn,
            Type::List(i) => Kind::List { item: i },
            Type::Table(i) => Kind::Table { item: i },
            Type::Optional(i) => Kind::Optional {
                inner: i,
                niche: self.niche(i),
            },
            Type::Record { .. } | Type::Structural(_) => {
                let boxed = self.boxed(t);
                Kind::Record {
                    body: self.body(t, 0),
                    boxed,
                }
            }
            Type::Choice { .. } if is_variant(self.types, t) => Kind::Variant(self.variant(t)),
            Type::Choice { options, .. } => Kind::Choice {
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
