//! Writes numbers of any width one after another, highest bit first.

#[derive(Default)]
pub(super) struct Bits {
    pub(super) bytes: Vec<u8>,
    /// Bits not yet written, in the low end of `pending`.
    pending: u64,
    count: u32,
}

impl Bits {
    /// Appends the lowest `width` bits of `value`, at most 40 of them.
    pub(super) fn put(&mut self, value: u64, width: u32) {
        self.pending = self.pending << width | value & ((1 << width) - 1);
        self.count += width;
        while self.count >= 8 {
            self.count -= 8;
            self.bytes.push((self.pending >> self.count) as u8);
        }
    }

    pub(super) fn zeros(&mut self, mut count: u32) {
        while count > 0 {
            let step = count.min(32);
            self.put(0, step);
            count -= step;
        }
    }

    pub(super) fn align(&mut self) {
        self.put(0, (8 - self.count) % 8);
    }
}
