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
	pub fn open(path: &Path) -> io::Result<Log> {
		let file = File::options().append(true).create(true).open(path)?;
		// Before the thread starts, as it stops when the queue is closed
		lock_queue().open = true;
		let thread = thread::Builder::new()
			.name("async_stdout".into())
			.spawn(move || write_messages(BufWriter::new(file)))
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
fn write_messages(mut out: impl Write) {
	write_text(&mut out, format!("====== gmsv_async_stdout {} ======\n", Local::now()).as_bytes()).ok();
	out.flush().ok();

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

		write_text(&mut out, &messages).ok();
		out.flush().ok();
		messages.clear();
		thread::sleep(BATCH_INTERVAL);
	}

	write_text(
		&mut out,
		format!("====== gmsv_async_stdout closed {} ======\n", Local::now()).as_bytes(),
	)
	.ok();
	out.flush().ok();
}

/// The engine opens the log in text mode, which means `\r\n` line endings on Windows.
fn write_text(out: &mut impl Write, text: &[u8]) -> io::Result<()> {
	if !cfg!(windows) {
		return out.write_all(text);
	}
	for line in text.split_inclusive(|byte| *byte == b'\n') {
		match line.strip_suffix(b"\n") {
			Some(line) => {
				out.write_all(line)?;
				out.write_all(b"\r\n")?;
			}
			None => out.write_all(line)?,
		}
	}
	Ok(())
}
