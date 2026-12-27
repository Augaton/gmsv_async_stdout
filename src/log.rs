//! Writes console messages to a file from a background thread.

use std::{
	fs::File,
	io::{self, BufWriter, Write},
	path::Path,
	sync::{
		Mutex,
		mpsc::{self, Receiver, Sender},
	},
	thread::{self, JoinHandle},
};

use chrono::Local;

use crate::BATCH_INTERVAL;

/// Shared by every thread that prints. `None` when no log is open.
static QUEUE: Mutex<Option<Sender<Vec<u8>>>> = Mutex::new(None);

fn set_queue(queue: Option<Sender<Vec<u8>>>) {
	*QUEUE.lock().unwrap_or_else(|err| err.into_inner()) = queue;
}

/// Queues a message. Never blocks on file I/O.
pub fn push(message: &[u8]) {
	if let Some(queue) = &*QUEUE.lock().unwrap_or_else(|err| err.into_inner()) {
		queue.send(message.to_vec()).ok();
	}
}

/// Dropping it writes the remaining messages, then closes the file.
pub struct Log(Option<JoinHandle<()>>);

impl Log {
	pub fn open(path: &Path) -> io::Result<Log> {
		let file = File::options().append(true).create(true).open(path)?;
		let (tx, rx) = mpsc::channel();
		let thread = thread::Builder::new()
			.name("async_stdout".into())
			.spawn(move || write_messages(rx, BufWriter::new(file)))?;
		set_queue(Some(tx));
		Ok(Log(Some(thread)))
	}
}

impl Drop for Log {
	fn drop(&mut self) {
		set_queue(None);
		if let Some(thread) = self.0.take() {
			thread.join().ok();
		}
	}
}

/// Runs until the queue is closed and empty. Write errors are ignored, as the engine does.
fn write_messages(queue: Receiver<Vec<u8>>, mut out: impl Write) {
	write_text(&mut out, format!("====== gmsv_async_stdout {} ======\n", Local::now()).as_bytes()).ok();
	out.flush().ok();

	while let Ok(message) = queue.recv() {
		write_text(&mut out, &message).ok();
		// Only flush once we have caught up
		for message in queue.try_iter() {
			write_text(&mut out, &message).ok();
		}
		out.flush().ok();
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
