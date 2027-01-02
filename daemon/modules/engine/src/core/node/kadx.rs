use std::cmp::Ordering;

pub struct Kadex;

impl Kadex {
    /// Orders two XOR distances, nearest first.
    ///
    /// The distance is compared from its last byte toward its first, because the node ID and the AssetKey hash are interpreted the same way by every node; another implementation must use this order to choose the same closest nodes.
    pub fn compare(x: &[u8], y: &[u8]) -> Ordering {
        if x.len() != y.len() {
            return x.len().cmp(&y.len());
        }

        if x.is_empty() {
            return Ordering::Equal;
        }

        for i in (0..x.len()).rev() {
            let o = x[i].cmp(&y[i]);
            if o != Ordering::Equal {
                return o;
            }
        }

        Ordering::Equal
    }
}
