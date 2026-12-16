//! Which voice components a reply is being read with (ppm/177). A reply holds a lease on its model's components from
//! its first piece to its last, the gaps between pieces included, so Remove cannot delete a model under a reply that is
//! still reading it. The speech queue alone covers only the moments a process runs.
use std::collections::HashMap;
use std::sync::{LazyLock, Mutex, MutexGuard};

static LEASES: LazyLock<Mutex<HashMap<&'static str, usize>>> = LazyLock::new(Mutex::default);

fn table() -> MutexGuard<'static, HashMap<&'static str, usize>> {
    LEASES.lock().unwrap_or_else(|p| p.into_inner())
}

/// Held while a reply reads with these components; released when dropped.
#[derive(Debug)]
pub(crate) struct Lease(Vec<&'static str>);

impl Drop for Lease {
    fn drop(&mut self) {
        let mut t = table();
        for c in &self.0 {
            if let Some(n) = t.get_mut(c) {
                *n -= 1;
                if *n == 0 {
                    t.remove(c);
                }
            }
        }
    }
}

pub(crate) fn take(components: &[&'static str]) -> Lease {
    let mut t = table();
    for c in components {
        *t.entry(c).or_default() += 1;
    }
    Lease(components.to_vec())
}

/// Runs `f` while no lease can be taken, when none of `components` is leased; `Err` names one that is.
pub(crate) fn unless_leased<T>(components: &[&'static str], f: impl FnOnce() -> T) -> Result<T, &'static str> {
    let t = table();
    if let Some(c) = components.iter().find(|c| t.contains_key(*c)) {
        return Err(c);
    }
    let out = f();
    drop(t);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_lease_blocks_its_components_until_dropped_and_leaves_others_free() {
        let a = take(&["test-lease-a", "test-lease-shared"]);
        let b = take(&["test-lease-shared"]);
        assert_eq!(unless_leased(&["test-lease-a"], || 1), Err("test-lease-a"));
        assert_eq!(unless_leased(&["test-lease-free"], || 2), Ok(2));
        drop(a);
        assert_eq!(unless_leased(&["test-lease-a"], || 3), Ok(3));
        assert_eq!(unless_leased(&["test-lease-shared"], || 4), Err("test-lease-shared"), "still held by the second reply");
        drop(b);
        assert_eq!(unless_leased(&["test-lease-shared"], || 5), Ok(5));
    }
}
