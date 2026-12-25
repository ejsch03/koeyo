//! How PipeWire's programs tell each other what they have and what they want: values that say
//! what they are ("PODs"), one after the other.

use super::sys::*;

/// Something that's told.
#[derive(Clone, Debug, PartialEq)]
pub enum Pod {
    Id(u32),
    Int(i32),
    Long(i64),
    Rectangle(u32, u32),
    Fraction(u32, u32),
    /// One of these, the first above all, which all are of the same kind.
    OneOf(Vec<Self>),
    /// From the second to the third, the first above all.
    Range(Box<[Self; 3]>),
    /// Any of these bits.
    Flags(i32),
}

impl Pod {
    /// Its kind, and what goes with that.
    fn write(&self) -> (u32, Vec<u8>) {
        let pair = |a: u32, b: u32| [a.to_ne_bytes(), b.to_ne_bytes()].concat();
        let choice = |kind: u32, values: &[Self]| {
            let values: Vec<_> = values.iter().map(Self::write).collect();
            let (of, len) = values
                .first()
                .map_or((0, 0), |(of, value)| (*of, value.len()));
            let mut all = [pair(kind, 0), pair(len as u32, of)].concat();
            values.iter().for_each(|(_, value)| all.extend(value));
            (SPA_TYPE_Choice, all)
        };
        match self {
            Self::Id(id) => (SPA_TYPE_Id, id.to_ne_bytes().into()),
            Self::Int(value) => (SPA_TYPE_Int, value.to_ne_bytes().into()),
            Self::Long(value) => (SPA_TYPE_Long, value.to_ne_bytes().into()),
            Self::Rectangle(width, height) => (SPA_TYPE_Rectangle, pair(*width, *height)),
            Self::Fraction(of, by) => (SPA_TYPE_Fraction, pair(*of, *by)),
            Self::OneOf(all) => {
                // (What's best is said first, and then again with the others.)
                let all: Vec<_> = all.first().into_iter().chain(all).cloned().collect();
                choice(SPA_CHOICE_Enum, &all)
            }
            Self::Range(range) => choice(SPA_CHOICE_Range, &**range),
            Self::Flags(flags) => choice(SPA_CHOICE_Flags, &[Self::Int(*flags)]),
        }
    }

    /// Reads one; of a choice, the first.
    fn read(kind: u32, value: &[u8]) -> Option<Self> {
        let number = |i: usize| Some(u32::from_ne_bytes(*value.get(4 * i..)?.first_chunk()?));
        Some(match kind {
            SPA_TYPE_Id => Self::Id(number(0)?),
            SPA_TYPE_Int => Self::Int(number(0)? as i32),
            SPA_TYPE_Long => Self::Long(i64::from_ne_bytes(*value.first_chunk()?)),
            SPA_TYPE_Rectangle => Self::Rectangle(number(0)?, number(1)?),
            SPA_TYPE_Fraction => Self::Fraction(number(0)?, number(1)?),
            SPA_TYPE_Choice if number(3)? != SPA_TYPE_Choice => {
                Self::read(number(3)?, value.get(16..)?)?
            }
            _ => return None,
        })
    }
}

/// Something with properties: `kind` is `SPA_TYPE_OBJECT_…`, and `id` what it's for.
pub struct Object(Vec<u64>);

impl Object {
    pub fn new(kind: u32, id: u32, properties: &[(u32, u32, Pod)]) -> Self {
        let mut body = [kind.to_ne_bytes(), id.to_ne_bytes()].concat();
        for (key, flags, pod) in properties {
            let (kind, value) = pod.write();
            for number in [*key, *flags, value.len() as u32, kind] {
                body.extend(number.to_ne_bytes());
            }
            body.extend(value);
            body.resize(body.len().next_multiple_of(8), 0);
        }
        let mut all = (body.len() as u32).to_ne_bytes().to_vec();
        all.extend(SPA_TYPE_Object.to_ne_bytes());
        all.extend(body);
        // They have to be aligned like this.
        let words = all.as_chunks().0.iter();
        Self(words.map(|word| u64::from_ne_bytes(*word)).collect())
    }

    pub fn as_ptr(&self) -> *const spa_pod {
        self.0.as_ptr().cast()
    }
}

/// The properties of something that was told, and their flags.
///
/// # Safety
/// `pod` must be null, or point to one that PipeWire gave.
pub unsafe fn properties(pod: *const spa_pod) -> Vec<(u32, u32, Pod)> {
    // SAFETY: that's up to the caller: it's as long as it says.
    let (kind, body) = unsafe {
        let Some(head) = pod.as_ref() else {
            return Vec::new();
        };
        let body = pod.add(1).cast::<u8>();
        (
            head.type_,
            std::slice::from_raw_parts(body, head.size as usize),
        )
    };
    if kind == SPA_TYPE_Object {
        read(body)
    } else {
        Vec::new()
    }
}

/// `body` is all of it but how long it is.
fn read(body: &[u8]) -> Vec<(u32, u32, Pod)> {
    let mut rest = body.get(8..).unwrap_or_default();
    let mut all = Vec::new();
    while let Some((head, after)) = rest.split_first_chunk::<16>() {
        let number = |i: usize| u32::from_ne_bytes([0, 1, 2, 3].map(|j| head[4 * i + j]));
        let len = number(2) as usize;
        let Some(value) = after.get(..len) else {
            break;
        };
        if let Some(pod) = Pod::read(number(3), value) {
            all.push((number(0), number(1), pod));
        }
        rest = after.get(len.next_multiple_of(8)..).unwrap_or_default();
    }
    all
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_told_is_understood() {
        let size = Pod::Rectangle(1920, 1080);
        let range = [
            size.clone(),
            Pod::Rectangle(1, 1),
            Pod::Rectangle(8192, 8192),
        ];
        let told = [
            (SPA_FORMAT_VIDEO_format, 0, Pod::Id(SPA_VIDEO_FORMAT_BGRx)),
            (
                SPA_FORMAT_VIDEO_modifier,
                8,
                Pod::OneOf(vec![Pod::Long(-5), Pod::Long(7)]),
            ),
            (SPA_FORMAT_VIDEO_size, 0, Pod::Range(Box::new(range))),
            (SPA_FORMAT_VIDEO_framerate, 0, Pod::Fraction(60, 1)),
            (SPA_PARAM_BUFFERS_dataType, 0, Pod::Flags(12)),
        ];
        let object = Object::new(SPA_TYPE_OBJECT_Format, SPA_PARAM_EnumFormat, &told);
        // SAFETY: it's one.
        let heard = unsafe { properties(object.as_ptr()) };
        let expected = [
            told[0].clone(),
            (SPA_FORMAT_VIDEO_modifier, 8, Pod::Long(-5)),
            (SPA_FORMAT_VIDEO_size, 0, size),
            told[3].clone(),
            (SPA_PARAM_BUFFERS_dataType, 0, Pod::Int(12)),
        ];
        assert_eq!(heard, expected);
        // SAFETY: that's allowed.
        assert!(unsafe { properties(std::ptr::null()) }.is_empty());
    }

    #[test]
    fn nonsense_is_turned_down() {
        for len in 0..64 {
            for byte in [0, 1, 3, 19, 0xff] {
                read(&vec![byte; len]);
            }
        }
    }
}
