//! SQL read-only/shape guard: arbitrary SQL strings must pass or return an
//! error, never panic or hang.
#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|sql: &str| {
    let _ = turbovault_sql::check_query_shape(sql);
});
