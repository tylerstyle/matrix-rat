#![no_main]

libfuzzer_sys::fuzz_target!(|data: &[u8]| matrix_rat_fuzz::targets::picture_metadata(data));
