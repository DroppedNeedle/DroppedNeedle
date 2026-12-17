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
        $crate::__sql_items! { $schema [] $($body)* }
    };
    ($($body:tt)*) => {
        $crate::__sql_items! { App [] $($body)* }
    };
}

#[doc(hidden)]
#[macro_export]
macro_rules! __sql_items {
    (
        $schema:ident [$($done:tt)*]
        $(#[$meta:meta])* $vis:vis fragment $name:ident = $first:tt $(+ $part:tt)* ;
        $($rest:tt)*
    ) => {
        $(#[$meta])*
        $vis const $name: &str = $crate::db::statement::__concatcp!($first $(, $part)*);
        $crate::__sql_items! { $schema [$($done)* (fragment $name)] $($rest)* }
    };
    (
        $schema:ident [$($done:tt)*]
        $(#[$meta:meta])* family $name:ident = $builder:path ;
        $($rest:tt)*
    ) => {
        $crate::__sql_items! { $schema [$($done)* (family $name $builder)] $($rest)* }
    };
    (
        $schema:ident [$($done:tt)*]
        $(#[$meta:meta])* $vis:vis row $name:ident for family [$($builder:path),+ $(,)?] {
            $($field:ident : $ty:ty),+ $(,)?
        }
        $($rest:tt)*
    ) => {
        $crate::__sql_row! { $(#[$meta])* $vis $name { $($field: $ty),+ } }
        $crate::__sql_items! {
            $schema [$($done)* (family_row $name [$($builder),+] [$($field),+])] $($rest)*
        }
    };
    (
        $schema:ident [$($done:tt)*]
        $(#[$meta:meta])* $vis:vis row $name:ident for [$($statement:path),+ $(,)?] {
            $($field:ident : $ty:ty),+ $(,)?
        }
        $($rest:tt)*
    ) => {
        $crate::__sql_row! { $(#[$meta])* $vis $name { $($field: $ty),+ } }
        $crate::__sql_items! {
            $schema [$($done)* (row $name [$($statement),+] [$($field),+])] $($rest)*
        }
    };
    (
        $schema:ident [$($done:tt)*]
        $(#[$meta:meta])* $vis:vis $name:ident = $first:tt $(+ $part:tt)* ;
        $($rest:tt)*
    ) => {
        $(#[$meta])*
        $vis const $name: $crate::db::statement::Statement = $crate::db::statement::Statement::new(
            concat!(module_path!(), "::", stringify!($name)),
            $crate::db::statement::__concatcp!($first $(, $part)*),
        );
        $crate::__sql_items! { $schema [$($done)* (statement $name)] $($rest)* }
    };
    ($schema:ident [$($done:tt)*]) => {
        /// This file's declarations, for the schema test.
        #[cfg(any(test, feature = "test-support"))]
        pub(crate) fn registered() -> $crate::db::statement::StatementFile {
            $crate::db::statement::StatementFile {
                module: module_path!(),
                schema: $crate::db::statement::Schema::$schema,
                declared: vec![$($crate::__sql_declared!($done)),*],
            }
        }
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

#[doc(hidden)]
#[macro_export]
macro_rules! __sql_declared {
    ((fragment $name:ident)) => {
        $crate::db::statement::Declared::Fragment(concat!(module_path!(), "::", stringify!($name)))
    };
    ((statement $name:ident)) => {
        $crate::db::statement::Declared::Statement($name)
    };
    ((family $name:ident $builder:path)) => {
        $crate::db::statement::Declared::Family($crate::sql_family!($name, $builder))
    };
    ((row $name:ident [$($statement:path),+] [$($field:ident),+])) => {
        $crate::db::statement::Declared::Row($crate::db::statement::RowShape::new(
            concat!(module_path!(), "::", stringify!($name)),
            &[$(stringify!($field)),+],
            &[$($statement),+],
            &[],
        ))
    };
    ((family_row $name:ident [$($builder:path),+] [$($field:ident),+])) => {
        $crate::db::statement::Declared::Row($crate::db::statement::RowShape::new(
            concat!(module_path!(), "::", stringify!($name)),
            &[$(stringify!($field)),+],
            &[],
            {
                const FAMILIES: &[$crate::db::statement::Family] =
                    &[$($crate::sql_family!(@row $builder)),+];
                FAMILIES
            },
        ))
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
