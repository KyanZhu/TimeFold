//! An SHM file is not a recovery source. Use it as independent evidence
//! that SQLite has reached the last commit, including after a WAL restart.
use super::*;

type Header = [u8; 48];
const VERSION: u32 = 3007000;

fn valid(h: &Header) -> bool {
    native(h) == VERSION
        && h[12] == 1
        && checksum([0, 0], &h[..40], cfg!(target_endian = "big"))
            == [native(&h[40..]), native(&h[44..])]
}

fn headers(f: &mut fs::File) -> Result<(Header, Header)> {
    f.rewind()?;
    let mut first = [0; 48];
    let mut second = [0; 48];
    f.read_exact(&mut first)?;
    f.read_exact(&mut second)?;
    Ok((first, second))
}

pub(super) struct Index {
    pub(super) head: Header,
    pub(super) rebuild: bool,
}

impl Evidence {
    pub(super) fn index(&mut self, f: &mut fs::File, wal: &mut fs::File) -> Result<Index> {
        if self.shm == 0 {
            return self.reject("IndexBlank");
        }
        if self.shm < 32768 || self.shm % 32768 != 0 {
            return self.reject("IndexSize");
        }
        let (first, second) = headers(f)?;
        if first == [0; 48] && second == first {
            let mut buf = [0; 4096];
            loop {
                let n = f.read(&mut buf)?;
                if n == 0 {
                    return self.reject("IndexBlank");
                }
                if buf[..n].iter().any(|b| *b != 0) {
                    return self.reject("IndexResidual");
                }
            }
        }
        let head = if first == second {
            if native(&first).swap_bytes() == VERSION {
                return self.reject("IndexEndian");
            }
            if native(&first) != VERSION {
                return self.reject("IndexVersion");
            }
            if first[12] != 1 {
                return self.reject("IndexUninitialized");
            }
            if !valid(&first) {
                return self.reject("IndexHeader");
            }
            first
        } else if valid(&second)
            && (first == [0; 48]
                || first[..40] == second[..40]
                || self.previous(wal, &first, &second)?)
        {
            second
        } else if valid(&first) && first[..40] == second[..40] {
            first
        } else {
            return self.reject("IndexSplit");
        };
        self.indexed = native(&head[16..]) as i64;
        Ok(Index {
            head,
            rebuild: first != second,
        })
    }

    // SQLite 3.45 walIndexWriteHdr publishes [1] first. Only accept two
    // different commits in that order, within the verified WAL prefix,
    // with an exact witness for the immediately preceding commit too.
    fn previous(&self, wal: &mut fs::File, old: &Header, new: &Header) -> Result<bool> {
        let n = native(&old[16..]) as i64;
        if !valid(old)
            || old[12..16] != new[12..16]
            || old[32..40] != new[32..40]
            || native(&old[8..]).wrapping_add(1) != native(&new[8..])
            || native(&new[16..]) as i64 != self.frames
            || n == 0
            || n >= self.frames
        {
            return Ok(false);
        }
        let mut frame = [0; 24];
        for i in n..self.frames {
            wal.seek(SeekFrom::Start(32 + (i as u64 - 1) * (self.page + 24)))?;
            wal.read_exact(&mut frame)?;
            let pages = be(&frame[4..]);
            if i == n {
                if pages == 0
                    || pages != native(&old[20..])
                    || frame[8..16] != old[32..40]
                    || be(&frame[16..]) != native(&old[24..])
                    || be(&frame[20..]) != native(&old[28..])
                {
                    return Ok(false);
                }
            } else if pages != 0 {
                return Ok(false);
            }
        }
        Ok(true)
    }

    // The exclusive FULL checkpoint and all tail checks already succeeded.
    // Reopen a second, pristine DB+WAL pair via the normal SQLite VFS.
    // Require both newly generated headers and the entire logical database
    // to agree. iChange is process-local and restarts on recovery.
    pub(super) fn corroborate(
        &self,
        dir: &Path,
        pair: &mut [(&str, fs::File)],
        checkpoint: &Connection,
        source: &mut fs::File,
        expected: Header,
    ) -> Result<()> {
        if self.frames <= 0 {
            return self.reject("IndexSplit");
        }
        let mut scratch = Scratch::new(dir)?;
        let result = (|| {
            for (name, input) in pair {
                scratch.copy(input, name)?;
            }
            let reference = existing(&scratch.dir)?;
            reference.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA query_only=ON; BEGIN;")?;
            let digest = transfer::database_hash(&reference)?;
            let mut index = fs::File::open(scratch.dir.join("db.sqlite-shm"))?;
            let (a, b) = headers(&mut index)?;
            if a != b
                || !valid(&a)
                || a[12..40] != expected[12..40]
                || transfer::database_hash(checkpoint)? != digest
            {
                return self.reject("IndexRebuild");
            }
            // SQLite 3.45 stores the page map and hash tables after byte 135.
            // Skip lock bytes on the live scratch connection.
            source.seek(SeekFrom::Start(136))?;
            index.seek(SeekFrom::Start(136))?;
            if transfer::digest(source)? != transfer::digest(index)? {
                return self.reject("IndexMap");
            }
            Ok(())
        })();
        scratch.finish(result)
    }

    // A shorter, frame-aligned WAL can still open and pass integrity
    // checks. Check for later frames even when both headers agree.
    pub(super) fn bounds(&self, source: &mut fs::File) -> Result<()> {
        let mut counters = [0; 24];
        source.seek(SeekFrom::Start(96))?;
        source.read_exact(&mut counters)?;
        let mut attempted = [0; 4];
        source.seek(SeekFrom::Start(128))?;
        source.read_exact(&mut attempted)?;
        if counters.chunks_exact(4).enumerate().any(|(i, b)| {
            let n = native(b);
            !(i > 0 && n == u32::MAX) && i64::from(n) > self.frames
        }) || i64::from(native(&attempted)) > self.frames
        {
            return self.reject("IndexMap");
        }
        // walIndexAppend clears a 32 KiB block when writing its first
        // entry. Only the current block can witness additional mappings.
        // Later, unused blocks can belong to a prior WAL generation.
        if self.frames > 0 {
            let slot = (self.frames as u64 - 1) + 136 / 4;
            let position = (slot / 4096) * 32768 + (slot % 4096) * 4;
            if position + 4 > self.shm as u64 {
                return self.reject("IndexMap");
            }
            source.seek(SeekFrom::Start(position))?;
            let mut page = [0; 4];
            source.read_exact(&mut page)?;
            if native(&page) == 0 {
                return self.reject("IndexMap");
            }
            if slot % 4096 != 4095 {
                source.read_exact(&mut page)?;
                if native(&page) != 0 {
                    return self.reject("IndexMap");
                }
            }
        }
        Ok(())
    }
}
