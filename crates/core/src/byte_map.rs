//! How a file's bytes are spread, block by block – for the hex view's map
//! of the whole file: each block's entropy (bits a byte, 0 to 8: 0 is one
//! value over and over, near 8 compressed or encrypted), how far its values
//! are from even (χ², which tells encrypted from compressed: random data
//! lands near 255, compressed data well above, a counting pattern near 0),
//! the kind of byte most of it is made of and its most frequent values.
//!
//! A file is cut into at most [`BLOCKS`] blocks of at least [`MIN_BLOCK`]
//! bytes (fewer bytes would show the same data with less entropy). A
//! [`Mapper`] looks at the start of each block first (a sample: quick, even
//! for a large file) and then, unless told not to, reads the blocks whole.

use std::fs::File;
use std::io::{self, Read as _, Seek as _, SeekFrom};
use std::ops::Range;
use std::path::Path;
use std::time::{Duration, Instant};

/// A file is cut into at most this many blocks.
pub const BLOCKS: u64 = 4096;
/// A block is at least this large.
pub const MIN_BLOCK: u64 = 4096;
/// Bytes looked at of a block first (its start).
pub const SAMPLE: u64 = 4096;
/// A block read whole is read in pieces of this size.
const PIECE: usize = 1 << 20;
/// A block is of a kind when at least this share of its bytes is.
const DOMINANT: f64 = 0.6;

/// The size of the blocks of a file `len` bytes long: a power of two, at
/// least [`MIN_BLOCK`], so that there are at most [`BLOCKS`].
pub fn block_size(len: u64) -> u64 {
    len.div_ceil(BLOCKS).max(MIN_BLOCK).next_power_of_two()
}

/// The kind of a byte – and of a block, by the kind most of it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Class {
    /// `00`: padding, empty space.
    Zero,
    /// `FF`: erased flash memory, filler.
    Ones,
    /// Printable ASCII, tabs and line breaks.
    Text,
    /// The other control characters (and DEL).
    Control,
    /// `80` to `FE`: no ASCII (UTF-8 beyond it, code, compressed data).
    High,
    /// No kind for most of the block.
    Mixed,
}

impl Class {
    /// The kind of `byte`.
    pub fn of(byte: u8) -> Self {
        match byte {
            0 => Self::Zero,
            0xFF => Self::Ones,
            b'\t' | b'\n' | b'\r' | 0x20..=0x7E => Self::Text,
            0x01..=0x1F | 0x7F => Self::Control,
            _ => Self::High,
        }
    }
}

/// What a block's bytes are like.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Stats {
    /// Bits a byte, 0 to 8.
    pub entropy: f32,
    /// χ² of the counts against all values being equally frequent.
    pub chi_square: f32,
    /// The kind most of it is.
    pub class: Class,
    /// The most frequent values with their share (0 to 1), most frequent
    /// first; `None` where there are fewer values.
    pub top: [Option<(u8, f32)>; 3],
    /// Bytes looked at.
    pub bytes: u64,
    /// Only a sample of the block was looked at.
    pub sampled: bool,
}

impl Stats {
    /// Whether the values are spread as in random data (encrypted, or a
    /// good compression): χ² within three standard deviations of 255 (its
    /// 255 degrees of freedom). `None` for too few bytes to tell (fewer
    /// than five expected for each value).
    pub fn random_like(&self) -> Option<bool> {
        if self.bytes < 256 * 5 {
            return None;
        }
        let spread = 3.0 * (2.0f32 * 255.0).sqrt();
        Some((self.chi_square - 255.0).abs() <= spread)
    }
}

/// How often each value occurs.
#[derive(Clone)]
pub struct Histogram {
    counts: [u64; 256],
    total: u64,
}

impl Default for Histogram {
    fn default() -> Self {
        Self { counts: [0; 256], total: 0 }
    }
}

impl Histogram {
    /// Counts `bytes`.
    pub fn add(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.counts[usize::from(b)] += 1;
        }
        self.total += bytes.len() as u64;
    }

    /// Bytes counted.
    pub fn total(&self) -> u64 {
        self.total
    }

    /// What the bytes counted are like (`sampled`: a part of a block only).
    pub fn stats(&self, sampled: bool) -> Stats {
        let total = self.total as f64;
        let mut entropy = 0.0;
        let mut chi_square = 0.0;
        let mut classes = [0u64; 5];
        let expected = total / 256.0;
        for (value, &count) in self.counts.iter().enumerate() {
            if count > 0 {
                let p = count as f64 / total;
                entropy -= p * p.log2();
                classes[Class::of(value as u8) as usize] += count;
            }
            if expected > 0.0 {
                chi_square += (count as f64 - expected).powi(2) / expected;
            }
        }
        let (most, &count) = classes.iter().enumerate().max_by_key(|(_, count)| **count).unwrap_or((5, &0));
        let class = match most {
            _ if total == 0.0 || (count as f64) < DOMINANT * total => Class::Mixed,
            0 => Class::Zero,
            1 => Class::Ones,
            2 => Class::Text,
            3 => Class::Control,
            _ => Class::High,
        };
        let mut order: Vec<(u8, u64)> = self.counts.iter().enumerate().filter(|(_, c)| **c > 0).map(|(v, c)| (v as u8, *c)).collect();
        // The most frequent first; of the same count the lower value.
        order.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
        let mut top = [None; 3];
        for (slot, (value, count)) in top.iter_mut().zip(order) {
            *slot = Some((value, (count as f64 / total) as f32));
        }
        Stats { entropy: entropy.max(0.0) as f32, chi_square: chi_square as f32, class, top, bytes: self.total, sampled }
    }
}

/// The blocks of a file and what is known of each so far.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ByteMap {
    /// The file's size.
    pub len: u64,
    /// Bytes a block (the last one may be shorter).
    pub block: u64,
    /// What each block is like; `None` while not looked at.
    pub blocks: Vec<Option<Stats>>,
}

impl ByteMap {
    /// A map of a file `len` bytes long, nothing looked at yet.
    pub fn new(len: u64) -> Self {
        let block = block_size(len);
        Self { len, block, blocks: vec![None; len.div_ceil(block) as usize] }
    }

    /// The bytes of block `ix`.
    pub fn range(&self, ix: usize) -> Range<u64> {
        let start = ix as u64 * self.block;
        start..(start + self.block).min(self.len)
    }

    /// The block at a share of the file (`0.0` its start, `1.0` its end).
    pub fn at(&self, share: f64) -> Option<usize> {
        let count = self.blocks.len();
        (count > 0).then(|| ((share.clamp(0.0, 1.0) * count as f64) as usize).min(count - 1))
    }
}

/// How far a [`Mapper`] is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    /// Looking at the start of each block; this many done.
    Samples(usize),
    /// Reading the blocks whole; this many done.
    Whole(usize),
    /// All there is to do done.
    Done,
}

/// Reads a file for its [`ByteMap`], a little at a time (on a thread of
/// the caller's).
pub struct Mapper {
    file: File,
    map_len: u64,
    block: u64,
    count: usize,
    whole: bool,
    stage: Stage,
    buf: Vec<u8>,
}

impl Mapper {
    /// Opens `path`. With `whole` the blocks are read whole after the
    /// samples (if a sample is less than a block); without (a file on the
    /// network) the samples are all.
    pub fn open(path: &Path, whole: bool) -> io::Result<Self> {
        let file = File::open(path)?;
        let len = file.metadata()?.len();
        let map = ByteMap::new(len);
        let stage = if map.blocks.is_empty() { Stage::Done } else { Stage::Samples(0) };
        Ok(Self { file, map_len: len, block: map.block, count: map.blocks.len(), whole, stage, buf: Vec::new() })
    }

    /// An empty map of the file opened, for what [`Self::step`] finds.
    pub fn map(&self) -> ByteMap {
        ByteMap::new(self.map_len)
    }

    /// How far it is.
    pub fn stage(&self) -> Stage {
        self.stage
    }

    /// Blocks in all.
    pub fn count(&self) -> usize {
        self.count
    }

    /// Looks at blocks for about `budget` (at least one): what was found,
    /// by the block's index – a block may come twice, sampled and whole.
    pub fn step(&mut self, budget: Duration) -> io::Result<Vec<(usize, Stats)>> {
        let start = Instant::now();
        let mut found = Vec::new();
        loop {
            match self.stage {
                Stage::Done => break,
                Stage::Samples(ix) => {
                    let sampled = SAMPLE < self.block_len(ix);
                    let stats = self.read(ix, SAMPLE, sampled)?;
                    found.push((ix, stats));
                    self.stage = if ix + 1 < self.count {
                        Stage::Samples(ix + 1)
                    } else if self.whole && SAMPLE < self.block {
                        Stage::Whole(0)
                    } else {
                        Stage::Done
                    };
                }
                Stage::Whole(ix) => {
                    let stats = self.read(ix, self.block, false)?;
                    found.push((ix, stats));
                    self.stage = if ix + 1 < self.count { Stage::Whole(ix + 1) } else { Stage::Done };
                }
            }
            if start.elapsed() >= budget {
                break;
            }
        }
        Ok(found)
    }

    fn block_len(&self, ix: usize) -> u64 {
        let start = ix as u64 * self.block;
        self.block.min(self.map_len - start)
    }

    /// Up to `len` bytes from block `ix`'s start.
    fn read(&mut self, ix: usize, len: u64, sampled: bool) -> io::Result<Stats> {
        let len = len.min(self.block_len(ix));
        self.file.seek(SeekFrom::Start(ix as u64 * self.block))?;
        let mut histogram = Histogram::default();
        let mut left = len;
        self.buf.resize(PIECE, 0);
        while left > 0 {
            let want = (left as usize).min(PIECE);
            let read = self.file.read(&mut self.buf[..want])?;
            if read == 0 {
                // Shorter now than when opened.
                break;
            }
            histogram.add(&self.buf[..read]);
            left -= read as u64;
        }
        Ok(histogram.stats(sampled))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stats(bytes: &[u8]) -> Stats {
        let mut h = Histogram::default();
        h.add(bytes);
        h.stats(false)
    }

    /// Bytes from a simple generator: as good as random for the counts.
    fn noise(len: usize, seed: u64) -> Vec<u8> {
        let mut x = seed | 1;
        (0..len)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                (x >> 24) as u8
            })
            .collect()
    }

    /// At least 4 KiB a block, at most 4096 blocks, a power of two.
    #[test]
    fn blocks() {
        assert_eq!(block_size(0), 4096);
        assert_eq!(block_size(100), 4096);
        assert_eq!(block_size(4096 * 4096), 4096);
        assert_eq!(block_size(4096 * 4096 + 1), 8192);
        assert_eq!(block_size(10 << 30), 4 << 20);
        let map = ByteMap::new(10_000);
        assert_eq!((map.blocks.len(), map.range(2)), (3, 8192..10_000));
        assert_eq!((map.at(0.0), map.at(0.5), map.at(1.0)), (Some(0), Some(1), Some(2)));
        assert_eq!(ByteMap::new(0).at(0.5), None);
    }

    /// One value: no entropy, as uneven as can be; two values equally
    /// often: one bit; text: of its kind; noise: near 8 bits and χ² near
    /// 255 – random; every value in turn: 8 bits too, but χ² 0 – not random.
    #[test]
    fn what_bytes_are_like() {
        let zeros = stats(&[0; 8192]);
        assert_eq!((zeros.entropy, zeros.class, zeros.top), (0.0, Class::Zero, [Some((0, 1.0)), None, None]));
        assert_eq!(zeros.chi_square, 8192.0 * 255.0);
        assert_eq!(zeros.random_like(), Some(false));
        assert_eq!(stats(&[0xFF; 4096]).class, Class::Ones);

        let two: Vec<u8> = (0..4096).map(|i| if i % 2 == 0 { 0x10 } else { 0x90 }).collect();
        let two = stats(&two);
        assert!((two.entropy - 1.0).abs() < 1e-6, "{}", two.entropy);
        // Half control characters, half high bytes: neither is most of it.
        assert_eq!(two.class, Class::Mixed);
        assert_eq!(two.top, [Some((0x10, 0.5)), Some((0x90, 0.5)), None]);

        let text = stats("Der Platzwart schaut nach dem Rechten.\r\n".repeat(100).as_bytes());
        assert_eq!(text.class, Class::Text);
        assert!((3.0..5.0).contains(&text.entropy), "{}", text.entropy);
        assert_eq!(text.top[0].map(|(v, _)| v), Some(b' '));

        let random = stats(&noise(64 * 1024, 7));
        assert!(random.entropy > 7.99, "{}", random.entropy);
        assert!((190.0..320.0).contains(&random.chi_square), "{}", random.chi_square);
        assert_eq!((random.class, random.random_like()), (Class::Mixed, Some(true)));

        let counting: Vec<u8> = (0..65_536u32).map(|i| i as u8).collect();
        let counting = stats(&counting);
        assert!((counting.entropy - 8.0).abs() < 1e-6);
        assert_eq!((counting.chi_square, counting.random_like()), (0.0, Some(false)));

        assert_eq!(stats(&noise(1000, 3)).random_like(), None, "too few to tell");
        let nothing = stats(&[]);
        assert_eq!((nothing.entropy, nothing.class, nothing.top), (0.0, Class::Mixed, [None; 3]));
        assert_eq!(Class::of(b'\n'), Class::Text);
        assert_eq!((Class::of(0x1B), Class::of(0x7F), Class::of(0x80), Class::of(0xFE)), (Class::Control, Class::Control, Class::High, Class::High));
    }

    /// A file of zeros, noise and text: the samples first (each block's
    /// start), then the blocks whole – which shows what a sample missed.
    /// Told not to read whole, the samples are all.
    #[test]
    fn samples_then_whole() {
        let dir = std::env::temp_dir().join(format!("platzwart-byte-map-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("gemischt.bin");
        // 4096 blocks of 8 KiB: the first quarter zeros; then noise; the
        // last quarter text – and in each block of the noise a second half
        // of zeros, which the samples do not see.
        let block = 8192usize;
        let mut bytes = vec![0u8; block * 1024];
        for b in 0..2048 {
            bytes.extend(noise(block / 2, b as u64 + 1));
            bytes.extend(vec![0; block / 2]);
        }
        bytes.extend("Zeile mit Text\n".repeat(block * 1024 / 15 + 1).as_bytes()[..block * 1024].iter());
        std::fs::write(&file, &bytes).unwrap();

        let mut mapper = Mapper::open(&file, true).unwrap();
        let mut map = mapper.map();
        assert_eq!((map.block, map.blocks.len(), mapper.count()), (8192, 4096, 4096));
        let mut sampled_noise = None;
        // Each block twice: sampled, then whole.
        let mut seen = vec![0u8; 4096];
        while mapper.stage() != Stage::Done {
            for (ix, stats) in mapper.step(Duration::from_millis(5)).unwrap() {
                seen[ix] += 1;
                assert_eq!(stats.sampled, seen[ix] == 1, "block {ix}");
                if stats.sampled && ix == 1500 {
                    sampled_noise = Some(stats);
                }
                map.blocks[ix] = Some(stats);
            }
        }
        assert!(seen.iter().all(|n| *n == 2));
        let sampled_noise = sampled_noise.unwrap();
        assert!(sampled_noise.entropy > 7.9 && sampled_noise.bytes == 4096, "{sampled_noise:?}");
        let at = |ix: usize| map.blocks[ix].unwrap();
        assert_eq!((at(0).class, at(1023).entropy), (Class::Zero, 0.0));
        let whole_noise = at(1500);
        assert!(!whole_noise.sampled && whole_noise.bytes == 8192);
        assert!((4.5..5.5).contains(&whole_noise.entropy), "half zeros: {}", whole_noise.entropy);
        assert_eq!(whole_noise.top[0].map(|(v, _)| v), Some(0));
        assert_eq!(at(4095).class, Class::Text);

        let mut mapper = Mapper::open(&file, false).unwrap();
        let mut steps = 0;
        while mapper.stage() != Stage::Done {
            assert!(mapper.step(Duration::from_secs(10)).unwrap().iter().all(|(_, s)| s.sampled));
            steps += 1;
        }
        assert_eq!(steps, 1, "4096 samples in one go");

        // Small: the samples are the blocks whole, read once.
        std::fs::write(&file, b"kurz").unwrap();
        let mut mapper = Mapper::open(&file, true).unwrap();
        let found = mapper.step(Duration::from_secs(10)).unwrap();
        assert_eq!(found.len(), 1);
        assert!(!found[0].1.sampled && found[0].1.bytes == 4 && mapper.stage() == Stage::Done);
        std::fs::write(&file, b"").unwrap();
        assert_eq!(Mapper::open(&file, true).unwrap().stage(), Stage::Done);
        std::fs::remove_dir_all(&dir).ok();
    }
}
