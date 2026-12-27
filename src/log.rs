//! Writes console messages to a file from a background thread.

use std::{
	fs::File,
	io::{self, BufWriter, Write},
	mem,
	path::Path,
	sync::{Condvar, Mutex, MutexGuard},
	thread::{self, JoinHandle},
};

use chrono::Local;

use crate::BATCH_INTERVAL;

/// Messages waiting to be written, one after the other. Shared by every thread that prints.
struct Queue {
	open: bool,
	messages: Vec<u8>,
}

static QUEUE: Mutex<Queue> = Mutex::new(Queue {
	open: false,
	messages: Vec::new(),
});
/// Signals the first message after a pause, or the end.
static CHANGED: Condvar = Condvar::new();

fn lock_queue() -> MutexGuard<'static, Queue> {
	QUEUE.lock().unwrap_or_else(|err| err.into_inner())
}

/// Queues a message, if a log is open. Never blocks on file I/O.
pub fn push(message: &[u8]) {
	let mut queue = lock_queue();
	if !queue.open {
		return;
	}
	let was_empty = queue.messages.is_empty();
	queue.messages.extend_from_slice(message);
	drop(queue);
	// Otherwise the thread already knows, and waking it up is what takes time
	if was_empty {
		CHANGED.notify_one();
	}
}

/// Only one can be open at a time. Dropping it writes the remaining messages, then closes the file.
pub struct Log(Option<JoinHandle<()>>);

impl Log {
	/// `timestamps` adds the time at the start of each line.
	pub fn open(path: &Path, timestamps: bool) -> io::Result<Log> {
		let file = File::options().append(true).create(true).open(path)?;
		// Before the thread starts, as it stops when the queue is closed
		lock_queue().open = true;
		let thread = thread::Builder::new()
			.name("async_stdout".into())
			.spawn(move || write_messages(BufWriter::new(file), timestamps))
			.inspect_err(|_| lock_queue().open = false)?;
		Ok(Log(Some(thread)))
	}
}

impl Drop for Log {
	fn drop(&mut self) {
		lock_queue().open = false;
		CHANGED.notify_one();
		if let Some(thread) = self.0.take() {
			thread.join().ok();
		}
	}
}

/// Runs until the queue is closed and empty. Write errors are ignored, as the engine does.
fn write_messages(out: impl Write, timestamps: bool) {
	let mut out = TextWriter { out, line_started: false };
	out.write(format!("====== gmsv_async_stdout {} ======\n", Local::now()), "").ok();

	let mut messages = Vec::new();
	loop {
		let mut queue = CHANGED
			.wait_while(lock_queue(), |queue| queue.open && queue.messages.is_empty())
			.unwrap_or_else(|err| err.into_inner());
		if queue.messages.is_empty() {
			break;
		}
		mem::swap(&mut queue.messages, &mut messages);
		drop(queue);

		// Shorter than the date and time of the engine, as the header already has the date
		let prefix = if timestamps {
			Local::now().format("[%H:%M:%S] ").to_string()
		} else {
			String::new()
		};
		out.write(&messages, &prefix).ok();
		messages.clear();
		thread::sleep(BATCH_INTERVAL);
	}

	out.write(format!("====== gmsv_async_stdout closed {} ======\n", Local::now()), "")
		.ok();
}

struct TextWriter<W> {
	out: W,
	/// The last write did not end with a new line
	line_started: bool,
}

impl<W: Write> TextWriter<W> {
	/// Writes and flushes text, with `prefix` before each line that is not empty.
	fn write(&mut self, text: impl AsRef<[u8]>, prefix: &str) -> io::Result<()> {
		// The engine opens the log in text mode
		let new_line: &[u8] = if cfg!(windows) { b"\r\n" } else { b"\n" };

		for line in text.as_ref().split_inclusive(|byte| *byte == b'\n') {
			let content = line.strip_suffix(b"\n");
			let ended = content.is_some();
			let content = content.unwrap_or(line);
			if !self.line_started && !content.is_empty() {
				self.out.write_all(prefix.as_bytes())?;
			}
			self.out.write_all(content)?;
			if ended {
				self.out.write_all(new_line)?;
			}
			self.line_started = !ended;
		}
		self.out.flush()
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn timestamps_are_only_at_the_start_of_lines() {
		let mut log = TextWriter {
			out: Vec::new(),
			line_started: false,
		};
		log.write("one\n\ntwo, in ", "[1] ").unwrap();
		log.write("two parts\nthree\n", "[2] ").unwrap();
		let written = String::from_utf8(log.out).unwrap().replace("\r\n", "\n");
		assert_eq!(written, "[1] one\n\n[1] two, in two parts\n[2] three\n");
	}
}
