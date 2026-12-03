#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| timbre_fuzz::http_cond(data));
