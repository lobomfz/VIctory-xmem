//! Exact integer reference for the normalized buffer conversion.

pub(super) fn norm_reference(a: u32, w: u32, signed: bool) -> u32 {
    let top = (1u32 << (w - u32::from(signed))) - 1;
    let s = if signed {
        ((a << (32 - w)) as i32) >> (32 - w)
    } else {
        a as i32
    };
    if signed && s <= -(top as i32) {
        return 0xbf800000;
    }
    let a = s.unsigned_abs();
    if a == 0 {
        return 0;
    }
    let mut e = 0i32;
    let mut t = u64::from(a);
    while t < u64::from(top) {
        t <<= 1;
        e -= 1;
    }
    let n = u64::from(a) << (23 - e);
    let mut q = n / u64::from(top);
    let rem = n % u64::from(top);
    if rem * 2 > u64::from(top) || (rem * 2 == u64::from(top) && q & 1 != 0) {
        q += 1;
    }
    if q == 1 << 24 {
        q >>= 1;
        e += 1;
    }
    ((e + 127) as u32) << 23 | (q as u32 & 0x7fffff) | (u32::from(s < 0) << 31)
}

#[test]
fn normalized_buffer_fma_matches_integer_reference() {
    let mut exact = 0;
    for signed in [false, true] {
        for width in 1..=16u32 {
            let bits = width + u32::from(signed);
            let top = (1u32 << width) - 1;
            let reciprocal = 1.0 / f64::from(top);
            let hi = reciprocal as f32;
            let lo = (reciprocal - f64::from(hi)) as f32;
            for code in 0..1u32 << bits {
                let sample = if signed {
                    (((code << (32 - bits)) as i32) >> (32 - bits)).max(-(top as i32))
                } else {
                    code as i32
                } as f32;
                let got = match width {
                    1 => sample,
                    2 => sample * hi,
                    _ => sample.mul_add(hi, sample * lo),
                };
                assert_eq!(
                    got.to_bits(),
                    norm_reference(code, bits, signed),
                    "bits={bits} signed={signed} code={code}"
                );
                exact += 1;
            }
        }
    }
    assert_eq!(exact, 393_210);
    println!("NORM_CPU_EXACT codes={exact}");
}
