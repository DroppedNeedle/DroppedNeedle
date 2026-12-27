//! Named SQL statements, declared so a test can check them against the
//! migrated schema.
//!
//! An area keeps its SQL in a file named `sql.rs` beside the code that runs
//! it. That file holds one [`sql!`](crate::sql) block, the functions that
//! build statement families with the closed types they take, and the macros
//! that write a shared rule for a given parameter or row alias:
//!
//! ```ignore
//! droppedneedle_kernel::sql! {
//!     /// Fixed text other statements are built from.
//!     fragment RUN_FROM = " FROM library_scan_runs r";
//!     /// One scan run.
//!     pub(crate) RUN_BY_ID = "SELECT " + RUN_COLUMNS + RUN_FROM + " WHERE r.id = ?1";
//!     /// The run list, one statement per sort and direction.
//!     family RUN_PAGES = run_page;
//!     /// What a statement answers: one field per column, in order.
//!     pub(super) row RunRow for [RUN_BY_ID] {
//!         id: String,
//!         updated_at: Millis,
//!     }
//! }
//! ```
//!
//! A block whose statements run against a v2 database (the exporter's)
//! starts with `schema = V2;`, and the provider cache file's block with
//! `schema = Cache;`; every other block is written against the application
//! schema.
//!
//! A statement becomes a [`Statement`] constant and a fragment a `&str`
//! constant. `+` joins literals and `&str` constants at compile time, so a
//! statement built from a column list is still one `&'static str`. A family
//! names a function whose parameters are all [`Choice`] types and which
//! returns the statement for those choices; no caller can splice a runtime
//! string into it.
//!
//! The block also writes `registered()`, the file's list, compiled only for
//! tests and the `test-support` feature. Each crate that holds a `sql.rs`
//! joins its files' lists in one function at its root, and the schema test
//! prepares every statement, and every family over every combination of
//! its choices, against a copy of the migrated template, or for a
//! `schema = V2` block against the v2 fixture database (a `schema = Cache`
//! block against a file built from the cache schema). Preparing proves
//! the tables and columns a statement names exist and that the text is one
//! valid statement; it does not prove the call site binds the right number
//! of values or the query plan.
//!
//! A `row` is a struct and its `read`, for a statement that answers more
//! than one column. `read` takes the columns by position, so a list of a
//! hundred thousand rows looks up no names, and the schema test holds each
//! statement in its `for` list to the struct: the columns it answers must
//! be the fields, by name and in order. A column with no name of its own
//! (`COUNT(*)`) takes an `AS`. A statement with a single column needs no
//! row. A family's row names its builders, `row Name for family [builder]`,
//! and the test holds every statement they make to it.

/// One named statement. Pass [`Statement::text`] to rusqlite.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Statement {
    name: &'static str,
    text: &'static str,
}

impl Statement {
    #[doc(hidden)]
    pub const fn new(name: &'static str, text: &'static str) -> Self {
        Self { name, text }
    }

    /// The module path and constant name, for the log and the schema test.
    pub const fn name(&self) -> &'static str {
        self.name
    }

    /// The SQL.
    pub const fn text(&self) -> &'static str {
        self.text
    }
}

/// A closed set of values a family's builder takes: every value, listed
/// once, so a test can build every statement the family can make.
pub trait Choice: Copy + std::fmt::Debug {
    /// Every value.
    fn all() -> Vec<Self>;
}

impl Choice for bool {
    fn all() -> Vec<Self> {
        vec![false, true]
    }
}

/// The length of an `IN (?, ?, ...)` list. The text differs only in the
/// number of placeholders, so the test builds lengths 1 and 3.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ListLen(usize);

impl ListLen {
    /// A list of `len` values.
    pub const fn new(len: usize) -> Self {
        Self(len)
    }

    /// The number of placeholders.
    pub const fn get(self) -> usize {
        self.0
    }

    /// `?, ?, ...` placeholders for an `IN (...)` list (empty when `self.0 == 0`).
    #[must_use]
    pub fn marks(self) -> String {
        if self.0 == 0 {
            return String::new();
        }
        let mut out = String::with_capacity(self.0 * 3 - 2);
        for index in 0..self.0 {
            if index > 0 {
                out.push_str(", ");
            }
            out.push('?');
        }
        out
    }
}

impl Choice for ListLen {
    fn all() -> Vec<Self> {
        vec![Self(1), Self(3)]
    }
}

impl<A: Choice> Choice for (A,) {
    fn all() -> Vec<Self> {
        A::all().into_iter().map(|a| (a,)).collect()
    }
}

impl<A: Choice, B: Choice> Choice for (A, B) {
    fn all() -> Vec<Self> {
        let mut all = Vec::new();
        for a in A::all() {
            for b in B::all() {
                all.push((a, b));
            }
        }
        all
    }
}

impl<A: Choice, B: Choice, C: Choice> Choice for (A, B, C) {
    fn all() -> Vec<Self> {
        <(A, (B, C))>::all()
            .into_iter()
            .map(|(a, (b, c))| (a, b, c))
            .collect()
    }
}

impl<A: Choice, B: Choice, C: Choice, D: Choice> Choice for (A, B, C, D) {
    fn all() -> Vec<Self> {
        <(A, (B, C, D))>::all()
            .into_iter()
            .map(|(a, (b, c, d))| (a, b, c, d))
            .collect()
    }
}

impl<A: Choice, B: Choice, C: Choice, D: Choice, E: Choice> Choice for (A, B, C, D, E) {
    fn all() -> Vec<Self> {
        <(A, (B, C, D, E))>::all()
            .into_iter()
            .map(|(a, (b, c, d, e))| (a, b, c, d, e))
            .collect()
    }
}

/// The most statements one family may make. A family over more is split.
pub const MAX_COMBINATIONS: usize = 4096;

/// One statement of a family: the choices it was built for, as `Debug`
/// writes them, and its text.
pub type Combination = (String, String);

/// A family builder: a function of one to five [`Choice`] parameters that
/// returns a statement.
pub trait Builder<Args> {
    /// Every statement the builder makes, or the number of combinations
    /// when that is over [`MAX_COMBINATIONS`].
    fn every_text(&self) -> Result<Vec<Combination>, usize>;
}

macro_rules! builder_for {
    ($($arg:ident $value:ident),+) => {
        impl<F, $($arg: Choice),+> Builder<($($arg,)+)> for F
        where
            F: Fn($($arg),+) -> String,
        {
            fn every_text(&self) -> Result<Vec<Combination>, usize> {
                let all = <($($arg,)+) as Choice>::all();
                if all.len() > MAX_COMBINATIONS {
                    return Err(all.len());
                }
                Ok(all
                    .into_iter()
                    .map(|choices| {
                        let label = format!("{choices:?}");
                        let ($($value,)+) = choices;
                        (label, self($($value),+))
                    })
                    .collect())
            }
        }
    };
}

builder_for!(A a);
builder_for!(A a, B b);
builder_for!(A a, B b, C c);
builder_for!(A a, B b, C c, D d);
builder_for!(A a, B b, C c, D d, E e);

/// A family as the schema test sees it: its name and every statement it
/// makes.
#[derive(Debug, Clone, Copy)]
pub struct Family {
    name: &'static str,
    combinations: fn() -> Result<Vec<Combination>, usize>,
}

impl Family {
    #[doc(hidden)]
    pub const fn new(
        name: &'static str,
        combinations: fn() -> Result<Vec<Combination>, usize>,
    ) -> Self {
        Self { name, combinations }
    }

    /// The module path and family name.
    pub const fn name(&self) -> &'static str {
        self.name
    }

    /// Every statement the family makes, or the number of combinations
    /// when that is over [`MAX_COMBINATIONS`].
    pub fn texts(&self) -> Result<Vec<String>, usize> {
        let made = self.combinations()?;
        Ok(made.into_iter().map(|(_, text)| text).collect())
    }

    /// [`Family::texts`], each with the choices it was built for, so a test
    /// can tell which statement of a family a choice was left out of.
    pub fn combinations(&self) -> Result<Vec<Combination>, usize> {
        (self.combinations)()
    }
}

/// The schema a `sql!` block's statements are written against.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Schema {
    /// The migrated application database.
    App,
    /// A v2 database, read by the exporter.
    V2,
    /// The provider cache file.
    Cache,
}

/// One declaration in a `sql!` block.
#[derive(Debug, Clone, Copy)]
pub enum Declared {
    /// A statement, prepared by the test.
    Statement(Statement),
    /// A fragment's name; a fragment is only ever part of other statements.
    Fragment(&'static str),
    /// A family, prepared over every combination.
    Family(Family),
    /// A row struct and the statements it reads.
    Row(RowShape),
}

/// A `row` declaration as the schema test sees it.
#[derive(Debug, Clone, Copy)]
pub struct RowShape {
    name: &'static str,
    columns: &'static [&'static str],
    statements: &'static [Statement],
    families: &'static [Family],
}

impl RowShape {
    #[doc(hidden)]
    pub const fn new(
        name: &'static str,
        columns: &'static [&'static str],
        statements: &'static [Statement],
        families: &'static [Family],
    ) -> Self {
        Self {
            name,
            columns,
            statements,
            families,
        }
    }

    /// The module path and struct name.
    pub const fn name(&self) -> &'static str {
        self.name
    }

    /// The struct's fields, in order.
    pub const fn columns(&self) -> &'static [&'static str] {
        self.columns
    }

    /// The statements read into it.
    pub const fn statements(&self) -> &'static [Statement] {
        self.statements
    }

    /// The families read into it.
    pub const fn families(&self) -> &'static [Family] {
        self.families
    }
}

/// The declarations of one `sql.rs`, in order.
#[derive(Debug, Clone)]
pub struct StatementFile {
    /// The file's module path, `droppedneedle_catalog::concerts::sql`.
    pub module: &'static str,
    /// The schema its statements are prepared against.
    pub schema: Schema,
    /// What the file declares.
    pub declared: Vec<Declared>,
}

/// An identifier from the database (a table name read from
/// `sqlite_schema`) quoted for SQL text. A name that cannot be listed ahead
/// of time goes through here and nowhere else.
pub fn quoted_identifier(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

#[doc(hidden)]
pub use const_format::concatcp as __concatcp;
#[doc(hidden)]
pub use rusqlite as __rusqlite;

/// Declare the statements, fragments and families of one `sql.rs`. See
/// [`db::statement`](crate::db::statement).
#[macro_export]
macro_rules! sql {
    (schema = $schema:ident; $($body:tt)*) => {
        $crate::__sql_batch! { __sql_emit_s, __sql_emit_r; [] $($body)* }

        /// This file's declarations, for the schema test.
        #[cfg(any(test, feature = "test-support"))]
        pub(crate) fn registered() -> $crate::db::statement::StatementFile {
            #[allow(unused_mut)]
            let mut declared = ::std::vec::Vec::new();
            $crate::__sql_batch! { __sql_reg_s, __sql_reg_r; [declared] $($body)* }
            $crate::db::statement::StatementFile {
                module: module_path!(),
                schema: $crate::db::statement::Schema::$schema,
                declared,
            }
        }
    };
    ($($body:tt)*) => {
        $crate::sql! { schema = App; $($body)* }
    };
}

/// Dispatches items in bounded batches (up to 16 semicolon items or 4 mixed/row
/// items per step) without carrying a growing `[$($done:tt)*]` accumulator, so
/// large `sql!` blocks expand well below Rust's default recursion limit and
/// shipping builds expand zero registration code.
#[doc(hidden)]
#[macro_export]
macro_rules! __sql_batch {
    // 16 semicolon items (fragments, families, statements)
    (
        $s_cb:ident, $r_cb:ident; [$($ctx:tt)*]
        $(#[$m1:meta])* $v1:vis $($w1:ident)+ = $f1:tt $(:: $fs1:ident)* $(+ $p1:tt $(:: $ps1:ident)*)* ;
        $(#[$m2:meta])* $v2:vis $($w2:ident)+ = $f2:tt $(:: $fs2:ident)* $(+ $p2:tt $(:: $ps2:ident)*)* ;
        $(#[$m3:meta])* $v3:vis $($w3:ident)+ = $f3:tt $(:: $fs3:ident)* $(+ $p3:tt $(:: $ps3:ident)*)* ;
        $(#[$m4:meta])* $v4:vis $($w4:ident)+ = $f4:tt $(:: $fs4:ident)* $(+ $p4:tt $(:: $ps4:ident)*)* ;
        $(#[$m5:meta])* $v5:vis $($w5:ident)+ = $f5:tt $(:: $fs5:ident)* $(+ $p5:tt $(:: $ps5:ident)*)* ;
        $(#[$m6:meta])* $v6:vis $($w6:ident)+ = $f6:tt $(:: $fs6:ident)* $(+ $p6:tt $(:: $ps6:ident)*)* ;
        $(#[$m7:meta])* $v7:vis $($w7:ident)+ = $f7:tt $(:: $fs7:ident)* $(+ $p7:tt $(:: $ps7:ident)*)* ;
        $(#[$m8:meta])* $v8:vis $($w8:ident)+ = $f8:tt $(:: $fs8:ident)* $(+ $p8:tt $(:: $ps8:ident)*)* ;
        $(#[$m9:meta])* $v9:vis $($w9:ident)+ = $f9:tt $(:: $fs9:ident)* $(+ $p9:tt $(:: $ps9:ident)*)* ;
        $(#[$m10:meta])* $v10:vis $($w10:ident)+ = $f10:tt $(:: $fs10:ident)* $(+ $p10:tt $(:: $ps10:ident)*)* ;
        $(#[$m11:meta])* $v11:vis $($w11:ident)+ = $f11:tt $(:: $fs11:ident)* $(+ $p11:tt $(:: $ps11:ident)*)* ;
        $(#[$m12:meta])* $v12:vis $($w12:ident)+ = $f12:tt $(:: $fs12:ident)* $(+ $p12:tt $(:: $ps12:ident)*)* ;
        $(#[$m13:meta])* $v13:vis $($w13:ident)+ = $f13:tt $(:: $fs13:ident)* $(+ $p13:tt $(:: $ps13:ident)*)* ;
        $(#[$m14:meta])* $v14:vis $($w14:ident)+ = $f14:tt $(:: $fs14:ident)* $(+ $p14:tt $(:: $ps14:ident)*)* ;
        $(#[$m15:meta])* $v15:vis $($w15:ident)+ = $f15:tt $(:: $fs15:ident)* $(+ $p15:tt $(:: $ps15:ident)*)* ;
        $(#[$m16:meta])* $v16:vis $($w16:ident)+ = $f16:tt $(:: $fs16:ident)* $(+ $p16:tt $(:: $ps16:ident)*)* ;
        $($rest:tt)*
    ) => {
        $crate::$s_cb! { [$($ctx)*] $(#[$m1])* $v1 $($w1)+ = $f1 $(:: $fs1)* $(+ $p1 $(:: $ps1)*)* ; }
        $crate::$s_cb! { [$($ctx)*] $(#[$m2])* $v2 $($w2)+ = $f2 $(:: $fs2)* $(+ $p2 $(:: $ps2)*)* ; }
        $crate::$s_cb! { [$($ctx)*] $(#[$m3])* $v3 $($w3)+ = $f3 $(:: $fs3)* $(+ $p3 $(:: $ps3)*)* ; }
        $crate::$s_cb! { [$($ctx)*] $(#[$m4])* $v4 $($w4)+ = $f4 $(:: $fs4)* $(+ $p4 $(:: $ps4)*)* ; }
        $crate::$s_cb! { [$($ctx)*] $(#[$m5])* $v5 $($w5)+ = $f5 $(:: $fs5)* $(+ $p5 $(:: $ps5)*)* ; }
        $crate::$s_cb! { [$($ctx)*] $(#[$m6])* $v6 $($w6)+ = $f6 $(:: $fs6)* $(+ $p6 $(:: $ps6)*)* ; }
        $crate::$s_cb! { [$($ctx)*] $(#[$m7])* $v7 $($w7)+ = $f7 $(:: $fs7)* $(+ $p7 $(:: $ps7)*)* ; }
        $crate::$s_cb! { [$($ctx)*] $(#[$m8])* $v8 $($w8)+ = $f8 $(:: $fs8)* $(+ $p8 $(:: $ps8)*)* ; }
        $crate::$s_cb! { [$($ctx)*] $(#[$m9])* $v9 $($w9)+ = $f9 $(:: $fs9)* $(+ $p9 $(:: $ps9)*)* ; }
        $crate::$s_cb! { [$($ctx)*] $(#[$m10])* $v10 $($w10)+ = $f10 $(:: $fs10)* $(+ $p10 $(:: $ps10)*)* ; }
        $crate::$s_cb! { [$($ctx)*] $(#[$m11])* $v11 $($w11)+ = $f11 $(:: $fs11)* $(+ $p11 $(:: $ps11)*)* ; }
        $crate::$s_cb! { [$($ctx)*] $(#[$m12])* $v12 $($w12)+ = $f12 $(:: $fs12)* $(+ $p12 $(:: $ps12)*)* ; }
        $crate::$s_cb! { [$($ctx)*] $(#[$m13])* $v13 $($w13)+ = $f13 $(:: $fs13)* $(+ $p13 $(:: $ps13)*)* ; }
        $crate::$s_cb! { [$($ctx)*] $(#[$m14])* $v14 $($w14)+ = $f14 $(:: $fs14)* $(+ $p14 $(:: $ps14)*)* ; }
        $crate::$s_cb! { [$($ctx)*] $(#[$m15])* $v15 $($w15)+ = $f15 $(:: $fs15)* $(+ $p15 $(:: $ps15)*)* ; }
        $crate::$s_cb! { [$($ctx)*] $(#[$m16])* $v16 $($w16)+ = $f16 $(:: $fs16)* $(+ $p16 $(:: $ps16)*)* ; }
        $crate::__sql_batch! { $s_cb, $r_cb; [$($ctx)*] $($rest)* }
    };
    // 8 semicolon items
    (
        $s_cb:ident, $r_cb:ident; [$($ctx:tt)*]
        $(#[$m1:meta])* $v1:vis $($w1:ident)+ = $f1:tt $(:: $fs1:ident)* $(+ $p1:tt $(:: $ps1:ident)*)* ;
        $(#[$m2:meta])* $v2:vis $($w2:ident)+ = $f2:tt $(:: $fs2:ident)* $(+ $p2:tt $(:: $ps2:ident)*)* ;
        $(#[$m3:meta])* $v3:vis $($w3:ident)+ = $f3:tt $(:: $fs3:ident)* $(+ $p3:tt $(:: $ps3:ident)*)* ;
        $(#[$m4:meta])* $v4:vis $($w4:ident)+ = $f4:tt $(:: $fs4:ident)* $(+ $p4:tt $(:: $ps4:ident)*)* ;
        $(#[$m5:meta])* $v5:vis $($w5:ident)+ = $f5:tt $(:: $fs5:ident)* $(+ $p5:tt $(:: $ps5:ident)*)* ;
        $(#[$m6:meta])* $v6:vis $($w6:ident)+ = $f6:tt $(:: $fs6:ident)* $(+ $p6:tt $(:: $ps6:ident)*)* ;
        $(#[$m7:meta])* $v7:vis $($w7:ident)+ = $f7:tt $(:: $fs7:ident)* $(+ $p7:tt $(:: $ps7:ident)*)* ;
        $(#[$m8:meta])* $v8:vis $($w8:ident)+ = $f8:tt $(:: $fs8:ident)* $(+ $p8:tt $(:: $ps8:ident)*)* ;
        $($rest:tt)*
    ) => {
        $crate::$s_cb! { [$($ctx)*] $(#[$m1])* $v1 $($w1)+ = $f1 $(:: $fs1)* $(+ $p1 $(:: $ps1)*)* ; }
        $crate::$s_cb! { [$($ctx)*] $(#[$m2])* $v2 $($w2)+ = $f2 $(:: $fs2)* $(+ $p2 $(:: $ps2)*)* ; }
        $crate::$s_cb! { [$($ctx)*] $(#[$m3])* $v3 $($w3)+ = $f3 $(:: $fs3)* $(+ $p3 $(:: $ps3)*)* ; }
        $crate::$s_cb! { [$($ctx)*] $(#[$m4])* $v4 $($w4)+ = $f4 $(:: $fs4)* $(+ $p4 $(:: $ps4)*)* ; }
        $crate::$s_cb! { [$($ctx)*] $(#[$m5])* $v5 $($w5)+ = $f5 $(:: $fs5)* $(+ $p5 $(:: $ps5)*)* ; }
        $crate::$s_cb! { [$($ctx)*] $(#[$m6])* $v6 $($w6)+ = $f6 $(:: $fs6)* $(+ $p6 $(:: $ps6)*)* ; }
        $crate::$s_cb! { [$($ctx)*] $(#[$m7])* $v7 $($w7)+ = $f7 $(:: $fs7)* $(+ $p7 $(:: $ps7)*)* ; }
        $crate::$s_cb! { [$($ctx)*] $(#[$m8])* $v8 $($w8)+ = $f8 $(:: $fs8)* $(+ $p8 $(:: $ps8)*)* ; }
        $crate::__sql_batch! { $s_cb, $r_cb; [$($ctx)*] $($rest)* }
    };
    // 4 semicolon items
    (
        $s_cb:ident, $r_cb:ident; [$($ctx:tt)*]
        $(#[$m1:meta])* $v1:vis $($w1:ident)+ = $f1:tt $(:: $fs1:ident)* $(+ $p1:tt $(:: $ps1:ident)*)* ;
        $(#[$m2:meta])* $v2:vis $($w2:ident)+ = $f2:tt $(:: $fs2:ident)* $(+ $p2:tt $(:: $ps2:ident)*)* ;
        $(#[$m3:meta])* $v3:vis $($w3:ident)+ = $f3:tt $(:: $fs3:ident)* $(+ $p3:tt $(:: $ps3:ident)*)* ;
        $(#[$m4:meta])* $v4:vis $($w4:ident)+ = $f4:tt $(:: $fs4:ident)* $(+ $p4:tt $(:: $ps4:ident)*)* ;
        $($rest:tt)*
    ) => {
        $crate::$s_cb! { [$($ctx)*] $(#[$m1])* $v1 $($w1)+ = $f1 $(:: $fs1)* $(+ $p1 $(:: $ps1)*)* ; }
        $crate::$s_cb! { [$($ctx)*] $(#[$m2])* $v2 $($w2)+ = $f2 $(:: $fs2)* $(+ $p2 $(:: $ps2)*)* ; }
        $crate::$s_cb! { [$($ctx)*] $(#[$m3])* $v3 $($w3)+ = $f3 $(:: $fs3)* $(+ $p3 $(:: $ps3)*)* ; }
        $crate::$s_cb! { [$($ctx)*] $(#[$m4])* $v4 $($w4)+ = $f4 $(:: $fs4)* $(+ $p4 $(:: $ps4)*)* ; }
        $crate::__sql_batch! { $s_cb, $r_cb; [$($ctx)*] $($rest)* }
    };
    // Mixed statement + row patterns (keeps interleaved files well below default recursion_limit)
    (
        $s_cb:ident, $r_cb:ident; [$($ctx:tt)*]
        $(#[$m1:meta])* $v1:vis $($w1:ident)+ = $f1:tt $(:: $fs1:ident)* $(+ $p1:tt $(:: $ps1:ident)*)* ;
        $(#[$rm2:meta])* $rv2:vis row $rn2:ident for $($rfk2:ident)? [ $($rt2:path),+ $(,)? ] { $($rf2:ident : $rty2:ty),+ $(,)? }
        $(#[$m3:meta])* $v3:vis $($w3:ident)+ = $f3:tt $(:: $fs3:ident)* $(+ $p3:tt $(:: $ps3:ident)*)* ;
        $(#[$rm4:meta])* $rv4:vis row $rn4:ident for $($rfk4:ident)? [ $($rt4:path),+ $(,)? ] { $($rf4:ident : $rty4:ty),+ $(,)? }
        $($rest:tt)*
    ) => {
        $crate::$s_cb! { [$($ctx)*] $(#[$m1])* $v1 $($w1)+ = $f1 $(:: $fs1)* $(+ $p1 $(:: $ps1)*)* ; }
        $crate::$r_cb! { [$($ctx)*] $(#[$rm2])* $rv2 row $rn2 for $($rfk2)? [ $($rt2),+ ] { $($rf2 : $rty2),+ } }
        $crate::$s_cb! { [$($ctx)*] $(#[$m3])* $v3 $($w3)+ = $f3 $(:: $fs3)* $(+ $p3 $(:: $ps3)*)* ; }
        $crate::$r_cb! { [$($ctx)*] $(#[$rm4])* $rv4 row $rn4 for $($rfk4)? [ $($rt4),+ ] { $($rf4 : $rty4),+ } }
        $crate::__sql_batch! { $s_cb, $r_cb; [$($ctx)*] $($rest)* }
    };
    (
        $s_cb:ident, $r_cb:ident; [$($ctx:tt)*]
        $(#[$m1:meta])* $v1:vis $($w1:ident)+ = $f1:tt $(:: $fs1:ident)* $(+ $p1:tt $(:: $ps1:ident)*)* ;
        $(#[$m2:meta])* $v2:vis $($w2:ident)+ = $f2:tt $(:: $fs2:ident)* $(+ $p2:tt $(:: $ps2:ident)*)* ;
        $(#[$rm3:meta])* $rv3:vis row $rn3:ident for $($rfk3:ident)? [ $($rt3:path),+ $(,)? ] { $($rf3:ident : $rty3:ty),+ $(,)? }
        $($rest:tt)*
    ) => {
        $crate::$s_cb! { [$($ctx)*] $(#[$m1])* $v1 $($w1)+ = $f1 $(:: $fs1)* $(+ $p1 $(:: $ps1)*)* ; }
        $crate::$s_cb! { [$($ctx)*] $(#[$m2])* $v2 $($w2)+ = $f2 $(:: $fs2)* $(+ $p2 $(:: $ps2)*)* ; }
        $crate::$r_cb! { [$($ctx)*] $(#[$rm3])* $rv3 row $rn3 for $($rfk3)? [ $($rt3),+ ] { $($rf3 : $rty3),+ } }
        $crate::__sql_batch! { $s_cb, $r_cb; [$($ctx)*] $($rest)* }
    };
    (
        $s_cb:ident, $r_cb:ident; [$($ctx:tt)*]
        $(#[$m1:meta])* $v1:vis $($w1:ident)+ = $f1:tt $(:: $fs1:ident)* $(+ $p1:tt $(:: $ps1:ident)*)* ;
        $(#[$rm2:meta])* $rv2:vis row $rn2:ident for $($rfk2:ident)? [ $($rt2:path),+ $(,)? ] { $($rf2:ident : $rty2:ty),+ $(,)? }
        $(#[$m3:meta])* $v3:vis $($w3:ident)+ = $f3:tt $(:: $fs3:ident)* $(+ $p3:tt $(:: $ps3:ident)*)* ;
        $($rest:tt)*
    ) => {
        $crate::$s_cb! { [$($ctx)*] $(#[$m1])* $v1 $($w1)+ = $f1 $(:: $fs1)* $(+ $p1 $(:: $ps1)*)* ; }
        $crate::$r_cb! { [$($ctx)*] $(#[$rm2])* $rv2 row $rn2 for $($rfk2)? [ $($rt2),+ ] { $($rf2 : $rty2),+ } }
        $crate::$s_cb! { [$($ctx)*] $(#[$m3])* $v3 $($w3)+ = $f3 $(:: $fs3)* $(+ $p3 $(:: $ps3)*)* ; }
        $crate::__sql_batch! { $s_cb, $r_cb; [$($ctx)*] $($rest)* }
    };
    (
        $s_cb:ident, $r_cb:ident; [$($ctx:tt)*]
        $(#[$rm1:meta])* $rv1:vis row $rn1:ident for $($rfk1:ident)? [ $($rt1:path),+ $(,)? ] { $($rf1:ident : $rty1:ty),+ $(,)? }
        $(#[$m2:meta])* $v2:vis $($w2:ident)+ = $f2:tt $(:: $fs2:ident)* $(+ $p2:tt $(:: $ps2:ident)*)* ;
        $(#[$m3:meta])* $v3:vis $($w3:ident)+ = $f3:tt $(:: $fs3:ident)* $(+ $p3:tt $(:: $ps3:ident)*)* ;
        $($rest:tt)*
    ) => {
        $crate::$r_cb! { [$($ctx)*] $(#[$rm1])* $rv1 row $rn1 for $($rfk1)? [ $($rt1),+ ] { $($rf1 : $rty1),+ } }
        $crate::$s_cb! { [$($ctx)*] $(#[$m2])* $v2 $($w2)+ = $f2 $(:: $fs2)* $(+ $p2 $(:: $ps2)*)* ; }
        $crate::$s_cb! { [$($ctx)*] $(#[$m3])* $v3 $($w3)+ = $f3 $(:: $fs3)* $(+ $p3 $(:: $ps3)*)* ; }
        $crate::__sql_batch! { $s_cb, $r_cb; [$($ctx)*] $($rest)* }
    };
    // 4 row items
    (
        $s_cb:ident, $r_cb:ident; [$($ctx:tt)*]
        $(#[$rm1:meta])* $rv1:vis row $rn1:ident for $($rfk1:ident)? [ $($rt1:path),+ $(,)? ] { $($rf1:ident : $rty1:ty),+ $(,)? }
        $(#[$rm2:meta])* $rv2:vis row $rn2:ident for $($rfk2:ident)? [ $($rt2:path),+ $(,)? ] { $($rf2:ident : $rty2:ty),+ $(,)? }
        $(#[$rm3:meta])* $rv3:vis row $rn3:ident for $($rfk3:ident)? [ $($rt3:path),+ $(,)? ] { $($rf3:ident : $rty3:ty),+ $(,)? }
        $(#[$rm4:meta])* $rv4:vis row $rn4:ident for $($rfk4:ident)? [ $($rt4:path),+ $(,)? ] { $($rf4:ident : $rty4:ty),+ $(,)? }
        $($rest:tt)*
    ) => {
        $crate::$r_cb! { [$($ctx)*] $(#[$rm1])* $rv1 row $rn1 for $($rfk1)? [ $($rt1),+ ] { $($rf1 : $rty1),+ } }
        $crate::$r_cb! { [$($ctx)*] $(#[$rm2])* $rv2 row $rn2 for $($rfk2)? [ $($rt2),+ ] { $($rf2 : $rty2),+ } }
        $crate::$r_cb! { [$($ctx)*] $(#[$rm3])* $rv3 row $rn3 for $($rfk3)? [ $($rt3),+ ] { $($rf3 : $rty3),+ } }
        $crate::$r_cb! { [$($ctx)*] $(#[$rm4])* $rv4 row $rn4 for $($rfk4)? [ $($rt4),+ ] { $($rf4 : $rty4),+ } }
        $crate::__sql_batch! { $s_cb, $r_cb; [$($ctx)*] $($rest)* }
    };
    // 2-item combinations
    (
        $s_cb:ident, $r_cb:ident; [$($ctx:tt)*]
        $(#[$m1:meta])* $v1:vis $($w1:ident)+ = $f1:tt $(:: $fs1:ident)* $(+ $p1:tt $(:: $ps1:ident)*)* ;
        $(#[$m2:meta])* $v2:vis $($w2:ident)+ = $f2:tt $(:: $fs2:ident)* $(+ $p2:tt $(:: $ps2:ident)*)* ;
        $($rest:tt)*
    ) => {
        $crate::$s_cb! { [$($ctx)*] $(#[$m1])* $v1 $($w1)+ = $f1 $(:: $fs1)* $(+ $p1 $(:: $ps1)*)* ; }
        $crate::$s_cb! { [$($ctx)*] $(#[$m2])* $v2 $($w2)+ = $f2 $(:: $fs2)* $(+ $p2 $(:: $ps2)*)* ; }
        $crate::__sql_batch! { $s_cb, $r_cb; [$($ctx)*] $($rest)* }
    };
    (
        $s_cb:ident, $r_cb:ident; [$($ctx:tt)*]
        $(#[$m1:meta])* $v1:vis $($w1:ident)+ = $f1:tt $(:: $fs1:ident)* $(+ $p1:tt $(:: $ps1:ident)*)* ;
        $(#[$rm2:meta])* $rv2:vis row $rn2:ident for $($rfk2:ident)? [ $($rt2:path),+ $(,)? ] { $($rf2:ident : $rty2:ty),+ $(,)? }
        $($rest:tt)*
    ) => {
        $crate::$s_cb! { [$($ctx)*] $(#[$m1])* $v1 $($w1)+ = $f1 $(:: $fs1)* $(+ $p1 $(:: $ps1)*)* ; }
        $crate::$r_cb! { [$($ctx)*] $(#[$rm2])* $rv2 row $rn2 for $($rfk2)? [ $($rt2),+ ] { $($rf2 : $rty2),+ } }
        $crate::__sql_batch! { $s_cb, $r_cb; [$($ctx)*] $($rest)* }
    };
    (
        $s_cb:ident, $r_cb:ident; [$($ctx:tt)*]
        $(#[$rm1:meta])* $rv1:vis row $rn1:ident for $($rfk1:ident)? [ $($rt1:path),+ $(,)? ] { $($rf1:ident : $rty1:ty),+ $(,)? }
        $(#[$m2:meta])* $v2:vis $($w2:ident)+ = $f2:tt $(:: $fs2:ident)* $(+ $p2:tt $(:: $ps2:ident)*)* ;
        $($rest:tt)*
    ) => {
        $crate::$r_cb! { [$($ctx)*] $(#[$rm1])* $rv1 row $rn1 for $($rfk1)? [ $($rt1),+ ] { $($rf1 : $rty1),+ } }
        $crate::$s_cb! { [$($ctx)*] $(#[$m2])* $v2 $($w2)+ = $f2 $(:: $fs2)* $(+ $p2 $(:: $ps2)*)* ; }
        $crate::__sql_batch! { $s_cb, $r_cb; [$($ctx)*] $($rest)* }
    };
    (
        $s_cb:ident, $r_cb:ident; [$($ctx:tt)*]
        $(#[$rm1:meta])* $rv1:vis row $rn1:ident for $($rfk1:ident)? [ $($rt1:path),+ $(,)? ] { $($rf1:ident : $rty1:ty),+ $(,)? }
        $(#[$rm2:meta])* $rv2:vis row $rn2:ident for $($rfk2:ident)? [ $($rt2:path),+ $(,)? ] { $($rf2:ident : $rty2:ty),+ $(,)? }
        $($rest:tt)*
    ) => {
        $crate::$r_cb! { [$($ctx)*] $(#[$rm1])* $rv1 row $rn1 for $($rfk1)? [ $($rt1),+ ] { $($rf1 : $rty1),+ } }
        $crate::$r_cb! { [$($ctx)*] $(#[$rm2])* $rv2 row $rn2 for $($rfk2)? [ $($rt2),+ ] { $($rf2 : $rty2),+ } }
        $crate::__sql_batch! { $s_cb, $r_cb; [$($ctx)*] $($rest)* }
    };
    // Single remaining item
    (
        $s_cb:ident, $r_cb:ident; [$($ctx:tt)*]
        $(#[$m1:meta])* $v1:vis $($w1:ident)+ = $f1:tt $(:: $fs1:ident)* $(+ $p1:tt $(:: $ps1:ident)*)* ;
        $($rest:tt)*
    ) => {
        $crate::$s_cb! { [$($ctx)*] $(#[$m1])* $v1 $($w1)+ = $f1 $(:: $fs1)* $(+ $p1 $(:: $ps1)*)* ; }
        $crate::__sql_batch! { $s_cb, $r_cb; [$($ctx)*] $($rest)* }
    };
    (
        $s_cb:ident, $r_cb:ident; [$($ctx:tt)*]
        $(#[$rm1:meta])* $rv1:vis row $rn1:ident for $($rfk1:ident)? [ $($rt1:path),+ $(,)? ] { $($rf1:ident : $rty1:ty),+ $(,)? }
        $($rest:tt)*
    ) => {
        $crate::$r_cb! { [$($ctx)*] $(#[$rm1])* $rv1 row $rn1 for $($rfk1)? [ $($rt1),+ ] { $($rf1 : $rty1),+ } }
        $crate::__sql_batch! { $s_cb, $r_cb; [$($ctx)*] $($rest)* }
    };
    ($s_cb:ident, $r_cb:ident; [$($ctx:tt)*]) => {};
}

#[doc(hidden)]
#[macro_export]
macro_rules! __sql_emit_s {
    (
        []
        $(#[$meta:meta])* $vis:vis fragment $name:ident = $first:tt $(:: $fseg:ident)* $(+ $part:tt $(:: $pseg:ident)*)* ;
    ) => {
        $(#[$meta])*
        #[allow(unused_parens, clippy::double_parens)]
        $vis const $name: &str = $crate::db::statement::__concatcp!(
            $first $(:: $fseg)* $(, $part $(:: $pseg)*)*
        );
    };
    (
        []
        $(#[$meta:meta])* $vis:vis family $name:ident = $builder:path ;
    ) => {};
    (
        []
        $(#[$meta:meta])* $vis:vis $name:ident = $first:tt $(:: $fseg:ident)* $(+ $part:tt $(:: $pseg:ident)*)* ;
    ) => {
        $(#[$meta])*
        #[allow(unused_parens, clippy::double_parens)]
        $vis const $name: $crate::db::statement::Statement = $crate::db::statement::Statement::new(
            concat!(module_path!(), "::", stringify!($name)),
            $crate::db::statement::__concatcp!($first $(:: $fseg)* $(, $part $(:: $pseg)*)*),
        );
    };
}

#[doc(hidden)]
#[macro_export]
macro_rules! __sql_emit_r {
    (
        []
        $(#[$meta:meta])* $vis:vis row $name:ident for family [$($target:path),+] {
            $($field:ident : $ty:ty),+
        }
    ) => {
        $crate::__sql_row! { $(#[$meta])* $vis $name { $($field: $ty),+ } }
    };
    (
        []
        $(#[$meta:meta])* $vis:vis row $name:ident for [$($target:path),+] {
            $($field:ident : $ty:ty),+
        }
    ) => {
        $crate::__sql_row! { $(#[$meta])* $vis $name { $($field: $ty),+ } }
    };
}

#[doc(hidden)]
#[macro_export]
macro_rules! __sql_reg_s {
    (
        [$out:ident]
        $(#[$meta:meta])* $vis:vis fragment $name:ident = $first:tt $(:: $fseg:ident)* $(+ $part:tt $(:: $pseg:ident)*)* ;
    ) => {
        $out.push($crate::db::statement::Declared::Fragment(concat!(
            module_path!(),
            "::",
            stringify!($name),
        )));
    };
    (
        [$out:ident]
        $(#[$meta:meta])* $vis:vis family $name:ident = $builder:path ;
    ) => {
        $out.push($crate::db::statement::Declared::Family(
            $crate::sql_family!($name, $builder),
        ));
    };
    (
        [$out:ident]
        $(#[$meta:meta])* $vis:vis $name:ident = $first:tt $(:: $fseg:ident)* $(+ $part:tt $(:: $pseg:ident)*)* ;
    ) => {
        $out.push($crate::db::statement::Declared::Statement($name));
    };
}

#[doc(hidden)]
#[macro_export]
macro_rules! __sql_reg_r {
    (
        [$out:ident]
        $(#[$meta:meta])* $vis:vis row $name:ident for family [$($builder:path),+] {
            $($field:ident : $ty:ty),+
        }
    ) => {
        $out.push($crate::db::statement::Declared::Row(
            $crate::db::statement::RowShape::new(
                concat!(module_path!(), "::", stringify!($name)),
                &[$(stringify!($field)),+],
                &[],
                {
                    const FAMILIES: &[$crate::db::statement::Family] =
                        &[$($crate::sql_family!(@row $builder)),+];
                    FAMILIES
                },
            ),
        ));
    };
    (
        [$out:ident]
        $(#[$meta:meta])* $vis:vis row $name:ident for [$($statement:path),+] {
            $($field:ident : $ty:ty),+
        }
    ) => {
        $out.push($crate::db::statement::Declared::Row(
            $crate::db::statement::RowShape::new(
                concat!(module_path!(), "::", stringify!($name)),
                &[$(stringify!($field)),+],
                &[$($statement),+],
                &[],
            ),
        ));
    };
}

#[doc(hidden)]
#[macro_export]
macro_rules! __sql_row {
    ($(#[$meta:meta])* $vis:vis $name:ident { $($field:ident : $ty:ty),+ }) => {
        $(#[$meta])*
        $vis struct $name {
            $($vis $field: $ty),+
        }

        impl $name {
            /// One row, its columns in the order of the fields.
            #[allow(unused_assignments)]
            $vis fn read(
                row: &$crate::db::statement::__rusqlite::Row<'_>,
            ) -> $crate::db::statement::__rusqlite::Result<Self> {
                let mut at = 0;
                Ok(Self {
                    $($field: {
                        let value = row.get(at)?;
                        at += 1;
                        value
                    }),+
                })
            }
        }
    };
}

/// A family entry for the schema test: the builder run over every
/// combination of its choices. Written by `sql!` for each `family` line.
#[macro_export]
macro_rules! sql_family {
    ($name:ident, $builder:path) => {
        $crate::db::statement::Family::new(concat!(module_path!(), "::", stringify!($name)), || {
            $crate::db::statement::Builder::every_text(&$builder)
        })
    };
    (@row $builder:path) => {
        $crate::db::statement::Family::new(
            concat!(module_path!(), "::", stringify!($builder)),
            || $crate::db::statement::Builder::every_text(&$builder),
        )
    };
}

/// An enum or a struct whose values a family's builder takes. Writes the
/// type and its [`Choice`] list together, so there is no second list to
/// forget: every variant of an enum, every combination of a struct's
/// fields.
#[macro_export]
macro_rules! sql_choice {
    (
        $(#[$meta:meta])*
        $vis:vis enum $name:ident {
            $($(#[$variant_meta:meta])* $variant:ident),+ $(,)?
        }
    ) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        $vis enum $name {
            $($(#[$variant_meta])* $variant),+
        }

        impl $crate::db::statement::Choice for $name {
            fn all() -> Vec<Self> {
                vec![$(Self::$variant),+]
            }
        }
    };
    (
        $(#[$meta:meta])*
        $vis:vis struct $name:ident {
            $($(#[$field_meta:meta])* $field_vis:vis $field:ident : $ty:ty),+ $(,)?
        }
    ) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        $vis struct $name {
            $($(#[$field_meta])* $field_vis $field: $ty),+
        }

        impl $crate::db::statement::Choice for $name {
            fn all() -> Vec<Self> {
                let mut all = Vec::new();
                $crate::__sql_choice_fields!(all; []; $($field: $ty),+);
                all
            }
        }
    };
}

#[doc(hidden)]
#[macro_export]
macro_rules! __sql_choice_fields {
    ($all:ident; [$($done:ident)*]; $field:ident : $ty:ty $(, $rest:ident : $rest_ty:ty)*) => {
        for $field in <$ty as $crate::db::statement::Choice>::all() {
            $crate::__sql_choice_fields!($all; [$($done)* $field]; $($rest: $rest_ty),*);
        }
    };
    ($all:ident; [$($done:ident)*];) => {
        $all.push(Self { $($done),* });
    };
}

#[cfg(test)]
mod tests {
    use super::ListLen;

    #[test]
    fn list_len_marks_formats_zero_one_and_many() {
        assert_eq!(ListLen::new(0).marks(), "");
        assert_eq!(ListLen::new(1).marks(), "?");
        assert_eq!(ListLen::new(3).marks(), "?, ?, ?");
    }
}
