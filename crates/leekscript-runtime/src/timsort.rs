//! Java's `TimSort` (as used by `List.sort` / `Collections.sort` with a comparator),
//! reproduced step by step so that a user comparator sees exactly the same sequence of
//! calls (stdlib §1.9, operations §3.4): binary insertion sort below 32 elements, natural
//! runs (strictly descending runs reversed), merges with adaptive galloping (`MIN_GALLOP` 7)
//! and the same contract-violation detection points.
//!
//! The sort works on `Copy` items (the runtime sorts index permutations); the comparator is
//! fallible and its errors abort the sort, leaving the slice in the same intermediate state as
//! the reference.

use crate::error::RuntimeError;

const MIN_MERGE: isize = 32;
const MIN_GALLOP: isize = 7;

/// Message of Java's contract-violation exception.
pub const CONTRACT_VIOLATION: &str = "Comparison method violates its general contract!";

fn contract() -> RuntimeError {
    RuntimeError::interrupted(CONTRACT_VIOLATION)
}

fn oob(i: isize) -> RuntimeError {
    RuntimeError::interrupted(&format!("Index {i} out of bounds"))
}

fn get<T: Copy>(a: &[T], i: isize) -> Result<T, RuntimeError> {
    if i < 0 {
        return Err(oob(i));
    }
    a.get(i as usize).copied().ok_or_else(|| oob(i))
}

fn put<T: Copy>(a: &mut [T], i: isize, v: T) -> Result<(), RuntimeError> {
    if i < 0 || i as usize >= a.len() {
        return Err(oob(i));
    }
    a[i as usize] = v;
    Ok(())
}

/// `System.arraycopy` between two slices.
fn copy_between<T: Copy>(
    src: &[T],
    sp: isize,
    dst: &mut [T],
    dp: isize,
    n: isize,
) -> Result<(), RuntimeError> {
    if n <= 0 {
        return Ok(());
    }
    if sp < 0 || dp < 0 || (sp + n) as usize > src.len() || (dp + n) as usize > dst.len() {
        return Err(oob(sp.min(dp)));
    }
    dst[dp as usize..(dp + n) as usize].copy_from_slice(&src[sp as usize..(sp + n) as usize]);
    Ok(())
}

/// `System.arraycopy` within one slice (overlap-safe).
fn copy_within<T: Copy>(a: &mut [T], sp: isize, dp: isize, n: isize) -> Result<(), RuntimeError> {
    if n <= 0 {
        return Ok(());
    }
    if sp < 0 || dp < 0 || (sp + n) as usize > a.len() || (dp + n) as usize > a.len() {
        return Err(oob(sp.min(dp)));
    }
    a.copy_within(sp as usize..(sp + n) as usize, dp as usize);
    Ok(())
}

/// Sorts `a` with Java's TimSort. `c(x, y)` returns a negative, zero or positive int.
pub fn timsort<T, F>(a: &mut [T], c: F) -> Result<(), RuntimeError>
where
    T: Copy,
    F: FnMut(T, T) -> Result<i32, RuntimeError>,
{
    let hi = a.len() as isize;
    let mut lo: isize = 0;
    let mut n_remaining = hi - lo;
    if n_remaining < 2 {
        return Ok(());
    }
    let mut ts = TimSort {
        c,
        min_gallop: MIN_GALLOP,
        tmp: Vec::new(),
        run_base: Vec::new(),
        run_len: Vec::new(),
    };
    if n_remaining < MIN_MERGE {
        let init = ts.count_run_and_make_ascending(a, lo, hi)?;
        ts.binary_sort(a, lo, hi, lo + init)?;
        return Ok(());
    }
    let min_run = min_run_length(n_remaining);
    loop {
        let mut run_len = ts.count_run_and_make_ascending(a, lo, hi)?;
        if run_len < min_run {
            let force = if n_remaining <= min_run {
                n_remaining
            } else {
                min_run
            };
            ts.binary_sort(a, lo, lo + force, lo + run_len)?;
            run_len = force;
        }
        ts.run_base.push(lo);
        ts.run_len.push(run_len);
        ts.merge_collapse(a)?;
        lo += run_len;
        n_remaining -= run_len;
        if n_remaining == 0 {
            break;
        }
    }
    ts.merge_force_collapse(a)?;
    Ok(())
}

fn min_run_length(mut n: isize) -> isize {
    let mut r = 0;
    while n >= MIN_MERGE {
        r |= n & 1;
        n >>= 1;
    }
    n + r
}

struct TimSort<T, F> {
    c: F,
    min_gallop: isize,
    tmp: Vec<T>,
    run_base: Vec<isize>,
    run_len: Vec<isize>,
}

impl<T, F> TimSort<T, F>
where
    T: Copy,
    F: FnMut(T, T) -> Result<i32, RuntimeError>,
{
    fn cmp(&mut self, x: T, y: T) -> Result<i32, RuntimeError> {
        (self.c)(x, y)
    }

    fn binary_sort(
        &mut self,
        a: &mut [T],
        lo: isize,
        hi: isize,
        mut start: isize,
    ) -> Result<(), RuntimeError> {
        if start == lo {
            start += 1;
        }
        while start < hi {
            let pivot = get(a, start)?;
            let mut left = lo;
            let mut right = start;
            while left < right {
                let mid = ((left + right) as usize >> 1) as isize;
                if self.cmp(pivot, get(a, mid)?)? < 0 {
                    right = mid;
                } else {
                    left = mid + 1;
                }
            }
            let n = start - left;
            copy_within(a, left, left + 1, n)?;
            put(a, left, pivot)?;
            start += 1;
        }
        Ok(())
    }

    fn count_run_and_make_ascending(
        &mut self,
        a: &mut [T],
        lo: isize,
        hi: isize,
    ) -> Result<isize, RuntimeError> {
        let mut run_hi = lo + 1;
        if run_hi == hi {
            return Ok(1);
        }
        let x = get(a, run_hi)?;
        run_hi += 1;
        if self.cmp(x, get(a, lo)?)? < 0 {
            while run_hi < hi && self.cmp(get(a, run_hi)?, get(a, run_hi - 1)?)? < 0 {
                run_hi += 1;
            }
            a[lo as usize..run_hi as usize].reverse();
        } else {
            while run_hi < hi && self.cmp(get(a, run_hi)?, get(a, run_hi - 1)?)? >= 0 {
                run_hi += 1;
            }
        }
        Ok(run_hi - lo)
    }

    fn merge_collapse(&mut self, a: &mut [T]) -> Result<(), RuntimeError> {
        while self.run_len.len() > 1 {
            let mut n = self.run_len.len() as isize - 2;
            let rl = |i: isize, s: &Self| s.run_len[i as usize];
            if (n > 0 && rl(n - 1, self) <= rl(n, self) + rl(n + 1, self))
                || (n > 1 && rl(n - 2, self) <= rl(n, self) + rl(n - 1, self))
            {
                if rl(n - 1, self) < rl(n + 1, self) {
                    n -= 1;
                }
            } else if n < 0 || rl(n, self) > rl(n + 1, self) {
                break;
            }
            self.merge_at(a, n)?;
        }
        Ok(())
    }

    fn merge_force_collapse(&mut self, a: &mut [T]) -> Result<(), RuntimeError> {
        while self.run_len.len() > 1 {
            let mut n = self.run_len.len() as isize - 2;
            if n > 0 && self.run_len[(n - 1) as usize] < self.run_len[(n + 1) as usize] {
                n -= 1;
            }
            self.merge_at(a, n)?;
        }
        Ok(())
    }

    fn merge_at(&mut self, a: &mut [T], i: isize) -> Result<(), RuntimeError> {
        let iu = i as usize;
        let mut base1 = self.run_base[iu];
        let mut len1 = self.run_len[iu];
        let base2 = self.run_base[iu + 1];
        let mut len2 = self.run_len[iu + 1];
        self.run_len[iu] = len1 + len2;
        self.run_base.remove(iu + 1);
        self.run_len.remove(iu + 1);
        let k = self.gallop_right(get(a, base2)?, a, base1, len1, 0)?;
        base1 += k;
        len1 -= k;
        if len1 == 0 {
            return Ok(());
        }
        len2 = self.gallop_left(get(a, base1 + len1 - 1)?, a, base2, len2, len2 - 1)?;
        if len2 == 0 {
            return Ok(());
        }
        if len1 <= len2 {
            self.merge_lo(a, base1, len1, base2, len2)
        } else {
            self.merge_hi(a, base1, len1, base2, len2)
        }
    }

    fn gallop_left(
        &mut self,
        key: T,
        a: &[T],
        base: isize,
        len: isize,
        hint: isize,
    ) -> Result<isize, RuntimeError> {
        let mut last_ofs: isize = 0;
        let mut ofs: isize = 1;
        if self.cmp(key, get(a, base + hint)?)? > 0 {
            let max_ofs = len - hint;
            while ofs < max_ofs && self.cmp(key, get(a, base + hint + ofs)?)? > 0 {
                last_ofs = ofs;
                ofs = (ofs << 1) + 1;
                if ofs <= 0 || ofs > i32::MAX as isize {
                    ofs = max_ofs;
                }
            }
            if ofs > max_ofs {
                ofs = max_ofs;
            }
            last_ofs += hint;
            ofs += hint;
        } else {
            let max_ofs = hint + 1;
            while ofs < max_ofs && self.cmp(key, get(a, base + hint - ofs)?)? <= 0 {
                last_ofs = ofs;
                ofs = (ofs << 1) + 1;
                if ofs <= 0 || ofs > i32::MAX as isize {
                    ofs = max_ofs;
                }
            }
            if ofs > max_ofs {
                ofs = max_ofs;
            }
            let tmp = last_ofs;
            last_ofs = hint - ofs;
            ofs = hint - tmp;
        }
        last_ofs += 1;
        while last_ofs < ofs {
            let m = last_ofs + ((ofs - last_ofs) as usize >> 1) as isize;
            if self.cmp(key, get(a, base + m)?)? > 0 {
                last_ofs = m + 1;
            } else {
                ofs = m;
            }
        }
        Ok(ofs)
    }

    fn gallop_right(
        &mut self,
        key: T,
        a: &[T],
        base: isize,
        len: isize,
        hint: isize,
    ) -> Result<isize, RuntimeError> {
        let mut ofs: isize = 1;
        let mut last_ofs: isize = 0;
        if self.cmp(key, get(a, base + hint)?)? < 0 {
            let max_ofs = hint + 1;
            while ofs < max_ofs && self.cmp(key, get(a, base + hint - ofs)?)? < 0 {
                last_ofs = ofs;
                ofs = (ofs << 1) + 1;
                if ofs <= 0 || ofs > i32::MAX as isize {
                    ofs = max_ofs;
                }
            }
            if ofs > max_ofs {
                ofs = max_ofs;
            }
            let tmp = last_ofs;
            last_ofs = hint - ofs;
            ofs = hint - tmp;
        } else {
            let max_ofs = len - hint;
            while ofs < max_ofs && self.cmp(key, get(a, base + hint + ofs)?)? >= 0 {
                last_ofs = ofs;
                ofs = (ofs << 1) + 1;
                if ofs <= 0 || ofs > i32::MAX as isize {
                    ofs = max_ofs;
                }
            }
            if ofs > max_ofs {
                ofs = max_ofs;
            }
            last_ofs += hint;
            ofs += hint;
        }
        last_ofs += 1;
        while last_ofs < ofs {
            let m = last_ofs + ((ofs - last_ofs) as usize >> 1) as isize;
            if self.cmp(key, get(a, base + m)?)? < 0 {
                ofs = m;
            } else {
                last_ofs = m + 1;
            }
        }
        Ok(ofs)
    }

    fn ensure_tmp(&mut self, a: &[T], n: isize) {
        if (self.tmp.len() as isize) < n
            && let Some(&fill) = a.first()
        {
            self.tmp.resize(n as usize, fill);
        }
    }

    fn merge_lo(
        &mut self,
        a: &mut [T],
        base1: isize,
        mut len1: isize,
        base2: isize,
        mut len2: isize,
    ) -> Result<(), RuntimeError> {
        self.ensure_tmp(a, len1);
        let mut tmp = std::mem::take(&mut self.tmp);
        let r = self.merge_lo_inner(a, &mut tmp, base1, &mut len1, base2, &mut len2);
        self.tmp = tmp;
        r
    }

    #[allow(clippy::too_many_arguments)]
    fn merge_lo_inner(
        &mut self,
        a: &mut [T],
        tmp: &mut [T],
        base1: isize,
        len1: &mut isize,
        base2: isize,
        len2: &mut isize,
    ) -> Result<(), RuntimeError> {
        let mut cursor1: isize = 0;
        let mut cursor2 = base2;
        let mut dest = base1;
        copy_between(a, base1, tmp, cursor1, *len1)?;
        put(a, dest, get(a, cursor2)?)?;
        dest += 1;
        cursor2 += 1;
        *len2 -= 1;
        if *len2 == 0 {
            return copy_between(tmp, cursor1, a, dest, *len1);
        }
        if *len1 == 1 {
            copy_within(a, cursor2, dest, *len2)?;
            return put(a, dest + *len2, get(tmp, cursor1)?);
        }
        let mut min_gallop = self.min_gallop;
        'outer: loop {
            let mut count1: isize = 0;
            let mut count2: isize = 0;
            loop {
                if self.cmp(get(a, cursor2)?, get(tmp, cursor1)?)? < 0 {
                    put(a, dest, get(a, cursor2)?)?;
                    dest += 1;
                    cursor2 += 1;
                    count2 += 1;
                    count1 = 0;
                    *len2 -= 1;
                    if *len2 == 0 {
                        break 'outer;
                    }
                } else {
                    put(a, dest, get(tmp, cursor1)?)?;
                    dest += 1;
                    cursor1 += 1;
                    count1 += 1;
                    count2 = 0;
                    *len1 -= 1;
                    if *len1 == 1 {
                        break 'outer;
                    }
                }
                if (count1 | count2) >= min_gallop {
                    break;
                }
            }
            loop {
                count1 = self.gallop_right(get(a, cursor2)?, tmp, cursor1, *len1, 0)?;
                if count1 != 0 {
                    copy_between(tmp, cursor1, a, dest, count1)?;
                    dest += count1;
                    cursor1 += count1;
                    *len1 -= count1;
                    if *len1 <= 1 {
                        break 'outer;
                    }
                }
                put(a, dest, get(a, cursor2)?)?;
                dest += 1;
                cursor2 += 1;
                *len2 -= 1;
                if *len2 == 0 {
                    break 'outer;
                }
                count2 = self.gallop_left(get(tmp, cursor1)?, a, cursor2, *len2, 0)?;
                if count2 != 0 {
                    copy_within(a, cursor2, dest, count2)?;
                    dest += count2;
                    cursor2 += count2;
                    *len2 -= count2;
                    if *len2 == 0 {
                        break 'outer;
                    }
                }
                put(a, dest, get(tmp, cursor1)?)?;
                dest += 1;
                cursor1 += 1;
                *len1 -= 1;
                if *len1 == 1 {
                    break 'outer;
                }
                min_gallop -= 1;
                if !(count1 >= MIN_GALLOP || count2 >= MIN_GALLOP) {
                    break;
                }
            }
            if min_gallop < 0 {
                min_gallop = 0;
            }
            min_gallop += 2;
        }
        self.min_gallop = if min_gallop < 1 { 1 } else { min_gallop };
        if *len1 == 1 {
            copy_within(a, cursor2, dest, *len2)?;
            put(a, dest + *len2, get(tmp, cursor1)?)
        } else if *len1 == 0 {
            Err(contract())
        } else {
            copy_between(tmp, cursor1, a, dest, *len1)
        }
    }

    fn merge_hi(
        &mut self,
        a: &mut [T],
        base1: isize,
        mut len1: isize,
        base2: isize,
        mut len2: isize,
    ) -> Result<(), RuntimeError> {
        self.ensure_tmp(a, len2);
        let mut tmp = std::mem::take(&mut self.tmp);
        let r = self.merge_hi_inner(a, &mut tmp, base1, &mut len1, base2, &mut len2);
        self.tmp = tmp;
        r
    }

    #[allow(clippy::too_many_arguments)]
    fn merge_hi_inner(
        &mut self,
        a: &mut [T],
        tmp: &mut [T],
        base1: isize,
        len1: &mut isize,
        base2: isize,
        len2: &mut isize,
    ) -> Result<(), RuntimeError> {
        let tmp_base: isize = 0;
        copy_between(a, base2, tmp, tmp_base, *len2)?;
        let mut cursor1 = base1 + *len1 - 1;
        let mut cursor2 = tmp_base + *len2 - 1;
        let mut dest = base2 + *len2 - 1;
        put(a, dest, get(a, cursor1)?)?;
        dest -= 1;
        cursor1 -= 1;
        *len1 -= 1;
        if *len1 == 0 {
            return copy_between(tmp, tmp_base, a, dest - (*len2 - 1), *len2);
        }
        if *len2 == 1 {
            dest -= *len1;
            cursor1 -= *len1;
            copy_within(a, cursor1 + 1, dest + 1, *len1)?;
            return put(a, dest, get(tmp, cursor2)?);
        }
        let mut min_gallop = self.min_gallop;
        'outer: loop {
            let mut count1: isize = 0;
            let mut count2: isize = 0;
            loop {
                if self.cmp(get(tmp, cursor2)?, get(a, cursor1)?)? < 0 {
                    put(a, dest, get(a, cursor1)?)?;
                    dest -= 1;
                    cursor1 -= 1;
                    count1 += 1;
                    count2 = 0;
                    *len1 -= 1;
                    if *len1 == 0 {
                        break 'outer;
                    }
                } else {
                    put(a, dest, get(tmp, cursor2)?)?;
                    dest -= 1;
                    cursor2 -= 1;
                    count2 += 1;
                    count1 = 0;
                    *len2 -= 1;
                    if *len2 == 1 {
                        break 'outer;
                    }
                }
                if (count1 | count2) >= min_gallop {
                    break;
                }
            }
            loop {
                count1 =
                    *len1 - self.gallop_right(get(tmp, cursor2)?, a, base1, *len1, *len1 - 1)?;
                if count1 != 0 {
                    dest -= count1;
                    cursor1 -= count1;
                    *len1 -= count1;
                    copy_within(a, cursor1 + 1, dest + 1, count1)?;
                    if *len1 == 0 {
                        break 'outer;
                    }
                }
                put(a, dest, get(tmp, cursor2)?)?;
                dest -= 1;
                cursor2 -= 1;
                *len2 -= 1;
                if *len2 == 1 {
                    break 'outer;
                }
                count2 =
                    *len2 - self.gallop_left(get(a, cursor1)?, tmp, tmp_base, *len2, *len2 - 1)?;
                if count2 != 0 {
                    dest -= count2;
                    cursor2 -= count2;
                    *len2 -= count2;
                    copy_between(tmp, cursor2 + 1, a, dest + 1, count2)?;
                    if *len2 <= 1 {
                        break 'outer;
                    }
                }
                put(a, dest, get(a, cursor1)?)?;
                dest -= 1;
                cursor1 -= 1;
                *len1 -= 1;
                if *len1 == 0 {
                    break 'outer;
                }
                min_gallop -= 1;
                if !(count1 >= MIN_GALLOP || count2 >= MIN_GALLOP) {
                    break;
                }
            }
            if min_gallop < 0 {
                min_gallop = 0;
            }
            min_gallop += 2;
        }
        self.min_gallop = if min_gallop < 1 { 1 } else { min_gallop };
        if *len2 == 1 {
            dest -= *len1;
            cursor1 -= *len1;
            copy_within(a, cursor1 + 1, dest + 1, *len1)?;
            put(a, dest, get(tmp, cursor2)?)
        } else if *len2 == 0 {
            Err(contract())
        } else {
            copy_between(tmp, tmp_base, a, dest - (*len2 - 1), *len2)
        }
    }
}
