//! Bitwig's Flatpak sandbox ships an older glibc (2.42) than this system.
//! Recent glibc gave these float maths functions new symbol versions (2.43),
//! which the sandbox doesn't have, so the plugin would fail to load there.
//! Defining them here means the plugin uses its own copies instead. Each one
//! calls the double-precision version, which has existed in glibc for decades.

#[no_mangle]
pub extern "C" fn atan2f(y: f32, x: f32) -> f32 {
    (y as f64).atan2(x as f64) as f32
}

#[no_mangle]
pub extern "C" fn acosf(x: f32) -> f32 {
    (x as f64).acos() as f32
}

#[no_mangle]
pub extern "C" fn log10f(x: f32) -> f32 {
    (x as f64).log10() as f32
}
