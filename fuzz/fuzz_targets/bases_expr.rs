//! Bases expression parser and evaluator: arbitrary input must evaluate or
//! return an error, never panic, hang, or overflow memory/stack.
#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|source: &str| {
    turbovault_tools::bases::eval_expr_for_fuzz(source);
});
