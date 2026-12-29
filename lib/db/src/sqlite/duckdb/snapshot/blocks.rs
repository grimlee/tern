//! Indexed memory batches or independently decodable IPC streams in a single
//! anonymous file. A page jumps straight to its first block, including on an
//! uncached/deep page.
use std::{
	fs::File,
	io::{BufReader, BufWriter, Read, Seek, SeekFrom, Write},
	mem::size_of,
};

use arrow_array::RecordBatch;
use arrow_ipc::{reader::StreamReader, writer::StreamWriter};

use super::spill_error;
use crate::sqlite::Error;

pub(super) struct Blocks {
	mode:            Mode,
	pub(super) rows: u64,
}
enum Mode {
	Mem { batches: Vec<(u64, RecordBatch)>, buffers: u64 },
	Disk { file: File, index: Vec<Entry>, bytes: u64, cap: u64, index_cap: u64 },
}
struct Entry {
	first: u64,
	pos:   u64,
	len:   u64,
	rows:  usize,
}

impl Blocks {
	pub(super) fn new() -> Self {
		Self { mode: Mode::Mem { batches: vec![], buffers: 0 }, rows: 0 }
	}

	pub(super) fn in_memory(&self) -> bool {
		matches!(self.mode, Mode::Mem { .. })
	}

	pub(super) fn mem_bytes(&self) -> u64 {
		match &self.mode {
			Mode::Mem { batches, buffers } => {
				buffers.saturating_add((batches.capacity() * size_of::<(u64, RecordBatch)>()) as u64)
			},
			Mode::Disk { index, .. } => (index.capacity() * size_of::<Entry>()) as u64,
		}
	}

	pub(super) fn disk_bytes(&self) -> u64 {
		match self.mode {
			Mode::Disk { bytes, .. } => bytes,
			_ => 0,
		}
	}

	pub(super) fn predicted_bytes(&self, batch: &RecordBatch) -> u64 {
		let Mode::Mem { batches, buffers } = &self.mode else {
			return 0;
		};
		let cap = if batches.len() == batches.capacity() {
			batches.capacity().saturating_mul(2).max(4)
		} else {
			batches.capacity()
		};
		buffers
			.saturating_add(batch_size(batch))
			.saturating_add((cap.saturating_mul(size_of::<(u64, RecordBatch)>())) as u64)
	}

	pub(super) fn spill(
		&mut self,
		file: File,
		cap: u64,
		index_cap: u64,
		halt: &dyn Fn() -> bool,
	) -> Result<bool, String> {
		let old = std::mem::replace(&mut self.mode, Mode::Disk {
			file,
			index: vec![],
			bytes: 0,
			cap,
			index_cap,
		});
		let Mode::Mem { batches, .. } = old else {
			return Err("DuckDB snapshot already spilled".into());
		};
		self.rows = 0;
		for (_, batch) in batches {
			if !self.append(batch, halt)? {
				return Ok(false);
			}
		}
		Ok(true)
	}

	pub(super) fn append(
		&mut self,
		batch: RecordBatch,
		halt: &dyn Fn() -> bool,
	) -> Result<bool, String> {
		if halt() {
			return Err(super::stopped());
		}
		let n = batch.num_rows();
		if n == 0 {
			return Ok(true);
		}
		match &mut self.mode {
			Mode::Mem { batches, buffers } => {
				*buffers = buffers.saturating_add(batch_size(&batch));
				batches.push((self.rows, batch));
				self.rows += n as u64;
			},
			Mode::Disk { file, index, bytes, cap, index_cap } => {
				if index.len() == index.capacity()
					&& (index
						.capacity()
						.saturating_mul(2)
						.max(4)
						.saturating_mul(size_of::<Entry>())) as u64
						> *index_cap
				{
					return Ok(false);
				}
				// IPC owns a transient encoded body. Split exceptionally fat
				// batches before encoding; never try to encode a single value
				// larger than this snapshot.
				const FRAME_SOFT: u64 = 16 * 1024 * 1024;
				if batch.get_array_memory_size() as u64 > FRAME_SOFT {
					let logical = batch
						.columns()
						.iter()
						.try_fold(0u64, |sum, a| {
							a.to_data()
								.get_slice_memory_size()
								.map(|n| sum.saturating_add(n as u64))
						})
						.map_err(spill_error)?;
					if n == 1 && logical > *cap {
						return Ok(false);
					}
					if n > 1 && logical > FRAME_SOFT {
						let half = n / 2;
						return Ok(self.append(batch.slice(0, half), halt)?
							&& self.append(batch.slice(half, n - half), halt)?);
					}
				}
				let start = *bytes;
				// Limit the actual wire bytes, not a prediction; partial frames are
				// rolled back. Bisection near the cap preserves a complete
				// prefix rather than dropping a whole final batch.
				let left = cap.saturating_sub(start);
				let (result, overflow, written) = {
					let mut sink = Limited { out: file, left, bytes: 0, overflow: false };
					let res = (|| -> Result<(), arrow_schema::ArrowError> {
						let mut buffered = BufWriter::new(&mut sink);
						let mut writer = StreamWriter::try_new(&mut buffered, &batch.schema())?;
						writer.write(&batch)?;
						writer.finish()?;
						drop(writer);
						buffered.flush()?;
						Ok(())
					})();
					(res, sink.overflow, sink.bytes)
				};
				if overflow {
					file.set_len(start).map_err(spill_error)?;
					file.seek(SeekFrom::Start(start)).map_err(spill_error)?;
					if n == 1 {
						return Ok(false);
					}
					let half = n / 2;
					return Ok(self.append(batch.slice(0, half), halt)?
						&& self.append(batch.slice(half, n - half), halt)?);
				}
				result.map_err(spill_error)?;
				index.push(Entry { first: self.rows, pos: start, len: written, rows: n });
				*bytes += written;
				self.rows += n as u64;
			},
		}
		Ok(true)
	}

	pub(super) fn at(&mut self, row: u64) -> Result<(u64, RecordBatch), Error> {
		let invalid = || Error::Message("Invalid DuckDB snapshot block index".into());
		match &mut self.mode {
			Mode::Mem { batches, .. } => {
				let i = batches
					.partition_point(|(first, _)| *first <= row)
					.checked_sub(1)
					.ok_or_else(invalid)?;
				let (first, batch) = &batches[i];
				if row - *first >= batch.num_rows() as u64 {
					return Err(invalid());
				}
				Ok((*first, batch.clone()))
			},
			Mode::Disk { file, index, .. } => {
				let i = index
					.partition_point(|e| e.first <= row)
					.checked_sub(1)
					.ok_or_else(invalid)?;
				let e = &index[i];
				if row - e.first >= e.rows as u64 {
					return Err(invalid());
				}
				file.seek(SeekFrom::Start(e.pos))?;
				let mut reader = StreamReader::try_new(BufReader::new(file.take(e.len)), None)
					.map_err(|e| Error::Message(e.to_string()))?;
				let batch = reader
					.next()
					.ok_or_else(invalid)?
					.map_err(|e| Error::Message(e.to_string()))?;
				if batch.num_rows() != e.rows {
					return Err(invalid());
				}
				Ok((e.first, batch))
			},
		}
	}
}

fn batch_size(batch: &RecordBatch) -> u64 {
	// Buffer capacities include slice backing allocations. Overcounting shared
	// storage is safer than undercounting.
	let payload = batch.columns().iter().fold(0usize, |sum, a| {
		sum.saturating_add(
			a.get_array_memory_size()
				.max(a.to_data().get_slice_memory_size().unwrap_or(0)),
		)
	});
	payload.saturating_add(batch.num_columns() * size_of::<arrow_array::ArrayRef>()) as u64
}
struct Limited<'a> {
	out:      &'a mut File,
	left:     u64,
	bytes:    u64,
	overflow: bool,
}
impl Write for Limited<'_> {
	fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
		if buf.len() as u64 > self.left {
			self.overflow = true;
			return Err(std::io::Error::other("DuckDB snapshot size cap"));
		}
		let n = self.out.write(buf)?;
		self.left -= n as u64;
		self.bytes += n as u64;
		Ok(n)
	}

	fn flush(&mut self) -> std::io::Result<()> {
		self.out.flush()
	}
}
