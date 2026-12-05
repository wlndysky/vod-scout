//! Just enough AMF0 to read `width` and `height` from an `onMetaData` script tag.

/// Nested objects deeper than this are not walked (real metadata is one or two levels).
const MAX_DEPTH: u8 = 8;

/// `(width, height)` from an `onMetaData` tag body, when both are positive numbers.
pub(crate) fn meta_size(data: &[u8]) -> Option<(u32, u32)> {
    let mut r = Reader { data, at: 0, width: None, height: None };
    if r.byte()? != 2 || r.string16()? != b"onMetaData" {
        return None;
    }
    // some encoders end the array without its end marker; what was read before that still counts
    let _ = r.value(None, 0);
    let size = |v: f64| (v.is_finite() && v >= 1.0 && v <= f64::from(u16::MAX)).then_some(v as u32);
    Some((size(r.width?)?, size(r.height?)?))
}

struct Reader<'a> {
    data: &'a [u8],
    at: usize,
    width: Option<f64>,
    height: Option<f64>,
}

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let s = self.data.get(self.at..self.at.checked_add(n)?)?;
        self.at += n;
        Some(s)
    }
    fn byte(&mut self) -> Option<u8> {
        Some(self.take(1)?[0])
    }
    fn u16(&mut self) -> Option<usize> {
        let b = self.take(2)?;
        Some(usize::from(u16::from_be_bytes([b[0], b[1]])))
    }
    fn u32(&mut self) -> Option<usize> {
        let b = self.take(4)?;
        usize::try_from(u32::from_be_bytes([b[0], b[1], b[2], b[3]])).ok()
    }
    fn string16(&mut self) -> Option<&'a [u8]> {
        let n = self.u16()?;
        self.take(n)
    }

    /// Skip one value; a number under the key `width` / `height` is remembered.
    fn value(&mut self, key: Option<&[u8]>, depth: u8) -> Option<()> {
        if depth > MAX_DEPTH {
            return None;
        }
        match self.byte()? {
            0 => {
                let b = self.take(8)?;
                let v = f64::from_be_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]);
                match key {
                    Some(b"width") => self.width = Some(v),
                    Some(b"height") => self.height = Some(v),
                    _ => {}
                }
            }
            1 => {
                self.take(1)?;
            }
            2 => {
                self.string16()?;
            }
            3 => self.properties(depth)?,
            8 => {
                // ECMA array: a count, then properties like an object
                self.take(4)?;
                self.properties(depth)?;
            }
            10 => {
                for _ in 0..self.u32()? {
                    self.value(None, depth + 1)?;
                }
            }
            11 => {
                self.take(10)?;
            }
            12 => {
                let n = self.u32()?;
                self.take(n)?;
            }
            // null, undefined
            5 | 6 => {}
            _ => return None,
        }
        Some(())
    }

    /// Key / value pairs up to the empty key and object-end marker (9).
    fn properties(&mut self, depth: u8) -> Option<()> {
        loop {
            let key = self.string16()?;
            if key.is_empty() {
                return (self.byte()? == 9).then_some(());
            }
            self.value(Some(key), depth + 1)?;
        }
    }
}
