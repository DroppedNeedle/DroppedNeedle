//! The small expression language behind naming and tagging scripts.
//!
//! Naming scripts are templates: literal text with `{variable}`,
//! `{variable:02d}` or `{expression}` holes, rendered into a relative
//! path. Tagging scripts are line programs of `set field = expr`,
//! `append field = expr`, `delete field` and `if expr:` ... `else:` ...
//! `end`. Expressions are literals, variables, `[lists]` and calls to a
//! fixed set of safe functions. Evaluation is bounded (steps, value
//! sizes, total output) so a script can never run away.
//!
//! This is the only implementation of the language: settings validation
//! compiles scripts here too, so a script that saves also compiles.

mod expr;
mod program;
mod template;
#[cfg(test)]
mod tests;

#[cfg(test)]
use expr::ascii_fold;
pub use expr::{
    Budget, Expr, MAX_SOURCE_CHARACTERS, ScriptFault, Value, Variables, compile_expression,
    evaluate,
};
pub(crate) use expr::{initial_bucket, title_case};
pub use program::{Refresh, Statement, Target, compile_tagging, is_custom_name, run_tagging};
pub use template::{
    Segment, cased_extension, compile_naming, render_compiled_path, render_path, render_text,
};
pub(crate) use template::{
    check_path_limits, finish_path, format_number, render_compiled_text_with_budget,
};
#[cfg(test)]
use template::{fit_component_with_extension, reserved};
