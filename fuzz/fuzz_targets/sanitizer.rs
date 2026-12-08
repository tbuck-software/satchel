#![no_main]
use libfuzzer_sys::fuzz_target;
use satchel_core::email::sanitizer::sanitizer_invariant_violation;

fuzz_target!(|data: &[u8]| {
    let input = String::from_utf8_lossy(data);
    if let Some(violation) = sanitizer_invariant_violation(&input) {
        panic!("{violation}");
    }
});
