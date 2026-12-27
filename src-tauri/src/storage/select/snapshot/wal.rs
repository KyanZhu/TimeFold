//! Account for physical WAL bytes beyond SQLite's last recovered commit.
//! Use the bundled SQLite 3.45 format. This only validates evidence against
//! SQLite's decision. Never apply, rewrite or truncate any frames ourselves.
use super::*;
use std::io::{Read, Seek, SeekFrom};

fn be(b: &[u8]) -> u32 {
    u32::from_be_bytes(b[..4].try_into().unwrap())
}

fn native(b: &[u8]) -> u32 {
    u32::from_ne_bytes(b[..4].try_into().unwrap())
}

// SQLite walChecksumBytes, used by WalIndexHdr and by each chained frame.
fn checksum(mut state: [u32; 2], bytes: &[u8], big: bool) -> [u32; 2] {
    let word = |b: &[u8]| {
        if big {
            be(b)
        } else {
            u32::from_le_bytes(b[..4].try_into().unwrap())
        }
    };
    for pair in bytes.chunks_exact(8) {
        state[0] = state[0].wrapping_add(word(pair)).wrapping_add(state[1]);
        state[1] = state[1]
            .wrapping_add(word(&pair[4..]))
            .wrapping_add(state[0]);
    }
    state
}

struct Evidence {
    wal: u64,
    shm: i64,
    page: u64,
    indexed: i64,
    frames: i64,
    copied: i64,
    busy: i64,
}

impl Evidence {
    // All values are file sizes or SQLite counters. Never copy a path,
    // a database value, a salt, a checksum or an underlying OS error.
    fn reject<T>(&self, reason: &str) -> Result<T> {
        fail(format!(
            "storageWal{reason}|TFW1 w={} s={} p={} i={} f={} c={} b={}",
            self.wal, self.shm, self.page, self.indexed, self.frames, self.copied, self.busy
        ))
    }

    fn index(&mut self, f: &mut fs::File) -> Result<Option<[u8; 48]>> {
        self.shm = f.metadata()?.len() as i64;
        if self.shm == 0 {
            return Ok(None);
        }
        if self.shm < 32768 || self.shm % 32768 != 0 {
            return self.reject("IndexSize");
        }
        f.rewind()?;
        let mut h = [0; 48];
        let mut second = [0; 48];
        f.read_exact(&mut h)?;
        f.read_exact(&mut second)?;
        if h != second {
            return self.reject("IndexHeader");
        }
        if h == [0; 48] {
            let mut buf = [0; 4096];
            loop {
                let n = f.read(&mut buf)?;
                if n == 0 {
                    return Ok(None);
                }
                if buf[..n].iter().any(|b| *b != 0) {
                    return self.reject("IndexHeader");
                }
            }
        }
        if native(&h) != 3007000
            || h[12] != 1
            || checksum([0, 0], &h[..40], cfg!(target_endian = "big"))
                != [native(&h[40..]), native(&h[44..])]
        {
            return self.reject("IndexHeader");
        }
        self.indexed = native(&h[16..]) as i64;
        Ok(Some(h))
    }

    fn verify(&self, wal: &mut fs::File, index: Option<[u8; 48]>) -> Result<()> {
        if self.busy != 0 || self.frames < 0 || self.frames != self.copied {
            return self.reject("Checkpoint");
        }
        if !(512..=65536).contains(&self.page) || !self.page.is_power_of_two() {
            return self.reject("FrameSize");
        }
        let stride = self.page + 24;
        if self.wal == 0 && self.frames == 0 && self.indexed <= 0 {
            return Ok(());
        }
        if self.wal == 0 && self.indexed > 0 {
            return self.reject("IndexCommit");
        }
        if self.wal < 32 || (self.wal - 32) % stride != 0 {
            return self.reject("FrameSize");
        }
        let count = (self.wal - 32) / stride;
        if self.indexed >= 0 && self.frames != self.indexed {
            return self.reject("IndexCommit");
        }
        if self.frames == 0 || self.frames as u64 > count {
            return self.reject("NoCommit");
        }

        // SQLite recovered these frames independently in exclusive mode.
        // Match the supplied index to the *actual* final commit, including
        // its rolling checksum, rather than relying on mxFrame alone.
        wal.rewind()?;
        let mut header = [0; 32];
        wal.read_exact(&mut header)?;
        let big = header[3] & 1 != 0;
        let mut last = [0; 24];
        wal.seek(SeekFrom::Start(32 + (self.frames as u64 - 1) * stride))?;
        wal.read_exact(&mut last)?;
        let mut chain = [be(&last[16..]), be(&last[20..])];
        if let Some(h) = index {
            let size = u16::from_ne_bytes([h[14], h[15]]);
            if h[32..40] != header[16..24]
                || h[13] != u8::from(big)
                || (if size == 1 { 65536 } else { size as u64 }) != self.page
                || native(&h[20..]) != be(&last[4..])
                || [native(&h[24..]), native(&h[28..])] != chain
            {
                return self.reject("IndexCommit");
            }
        }
        if self.frames as u64 == count {
            return Ok(());
        }
        // Without independent evidence of the commit boundary, keep the
        // original strict rule. Never classify a partial frame as padding.
        if index.is_none() {
            return self.reject("TailUnproven");
        }
        wal.seek(SeekFrom::Start(32 + self.frames as u64 * stride))?;
        let mut frame = vec![0; stride as usize];
        let sequence = be(&header[12..]);
        let current = be(&header[16..]);
        let mut age = 0;
        let mut salt = be(&header[20..]);
        let mut run = 0;
        let mut committed = false;
        for _ in self.frames as u64..count {
            wal.read_exact(&mut frame)?;
            let previous = current.wrapping_sub(be(&frame[8..]));
            let random = be(&frame[12..]);
            let stored = [be(&frame[16..]), be(&frame[20..])];
            // A spill in the current generation or a later current-generation
            // frame after a gap is never a proven recycled region.
            if previous == 0 {
                return self.reject("CurrentTail");
            }
            if be(&frame) == 0 || previous < age || previous > sequence {
                return self.reject("TailUnproven");
            }
            if previous == age {
                if random != salt
                    || checksum(checksum(chain, &frame[..8], big), &frame[24..], big) != stored
                {
                    return self.reject("TailUnproven");
                }
            } else {
                // walRestartHdr increments salt-1 and replaces salt-2 after
                // checkpoint. The overwritten prefix of an older generation
                // is unavailable. Require at least two agreeing headers, a
                // valid remaining chain and a commit ending every old run.
                if random == salt || (age > 0 && (run < 2 || !committed)) {
                    return self.reject("TailUnproven");
                }
                age = previous;
                salt = random;
                run = 0;
            }
            committed = be(&frame[4..]) != 0;
            run += 1;
            chain = stored;
        }
        if run < 2 || !committed {
            return self.reject("TailUnproven");
        }
        Ok(())
    }
}

pub(super) fn check(
    conn: &Connection,
    wal: &mut fs::File,
    shm: Option<&mut fs::File>,
) -> Result<()> {
    let mut info = Evidence {
        wal: wal.metadata()?.len(),
        shm: -1,
        page: 0,
        indexed: -1,
        frames: -1,
        copied: -1,
        busy: -1,
    };
    let index = match shm {
        Some(f) => info.index(f)?,
        None => None,
    };
    conn.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA locking_mode=EXCLUSIVE;")?;
    info.page = conn.query_row("PRAGMA page_size", [], |r| r.get(0))?;
    (info.busy, info.frames, info.copied) =
        conn.query_row("PRAGMA wal_checkpoint(FULL)", [], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })?;
    info.verify(wal, index)
}
