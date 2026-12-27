//! Forwards the console from a background thread.
//!
//! The server also flushes the console after every message, and has to wait for the terminal or the
//! web console behind it. Writing to a pipe that we empty ourselves is much faster.

use std::{
	fs::{self, File},
	io::{self, PipeReader, PipeWriter, Read, Write},
	os::fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd, RawFd},
	path::Path,
	sync::atomic::{AtomicBool, Ordering},
	thread::{self, JoinHandle},
	time::Duration,
};

use crate::BATCH_INTERVAL;

/// How much output can be waiting before the server has to wait again. The most Linux allows by default.
const PIPE_SIZE: libc::c_int = 1024 * 1024;

/// How long to wait for a non-blocking stdout that takes nothing more, before losing output.
const MAX_STALL: Duration = Duration::from_secs(1);

/// Dropping it forwards the remaining output, then restores the console.
pub struct Forwarder {
	/// File descriptors that lead to our pipe, with what they were before
	replaced: Vec<(RawFd, OwnedFd)>,
	/// Closed to tell the thread to stop
	stop: Option<PipeWriter>,
	thread: Option<JoinHandle<()>>,
}

fn replace(fd: RawFd, new: impl AsFd) -> io::Result<()> {
	match unsafe { libc::dup2(new.as_fd().as_raw_fd(), fd) } {
		-1 => Err(io::Error::last_os_error()),
		_ => Ok(()),
	}
}

/// What the server writes its console to.
///
/// The public and dev branches do not use stdout, but open the terminal again as `/dev/tty`.
fn console_fds() -> Vec<RawFd> {
	let mut fds = vec![libc::STDOUT_FILENO];
	// If stdout is redirected, they are two separate outputs, and `/dev/tty` is left alone
	if unsafe { libc::tcgetsid(libc::STDOUT_FILENO) == libc::getsid(0) } {
		let open = fs::read_dir("/proc/self/fd").into_iter().flatten().flatten();
		fds.extend(
			open.filter(|fd| fs::read_link(fd.path()).is_ok_and(|target| target == Path::new("/dev/tty")))
				.filter_map(|fd| fd.file_name().to_str()?.parse::<RawFd>().ok()),
		);
	}
	fds
}

impl Forwarder {
	pub fn start() -> io::Result<Forwarder> {
		let out = File::from(io::stdout().as_fd().try_clone_to_owned()?);
		let (reader, writer) = io::pipe()?;
		// Only an optimisation, the default size works too
		unsafe { libc::fcntl(writer.as_raw_fd(), libc::F_SETPIPE_SZ, PIPE_SIZE) };

		let (stopped, stop) = io::pipe()?;
		// From here on, Drop cleans up
		let mut forwarder = Forwarder {
			replaced: Vec::new(),
			stop: Some(stop),
			thread: None,
		};
		forwarder.thread = Some(
			thread::Builder::new()
				.name("async_stdout".into())
				.spawn(move || forward(reader, out, stopped))?,
		);

		for fd in console_fds() {
			// SAFETY: it is open, and the server keeps it open
			let original = unsafe { BorrowedFd::borrow_raw(fd) }.try_clone_to_owned()?;
			replace(fd, &writer)?;
			forwarder.replaced.push((fd, original));
		}
		Ok(forwarder)
	}
}

impl Drop for Forwarder {
	fn drop(&mut self) {
		for (fd, original) in &self.replaced {
			replace(*fd, original).ok();
		}
		self.stop.take();
		if let Some(thread) = self.thread.take() {
			thread.join().ok();
		}
	}
}

/// Whether the thread holds output that it has not written yet.
static WRITING: AtomicBool = AtomicBool::new(false);

/// Whether some output has not been forwarded yet. Can be called from a signal handler.
pub fn is_pending() -> bool {
	let mut unread: libc::c_int = 0;
	unsafe { libc::ioctl(libc::STDOUT_FILENO, libc::FIONREAD, &mut unread) };
	unread > 0 || WRITING.load(Ordering::SeqCst)
}

/// Like `Write::write_all`, but also waits when `out` is non-blocking and full.
///
/// `stuck` is set once `out` has taken nothing for `MAX_STALL`. There is no more waiting until it
/// takes something again, or the server would have to wait too.
fn write_all(out: &mut (impl Write + AsFd), mut bytes: &[u8], stuck: &mut bool) -> io::Result<()> {
	while !bytes.is_empty() {
		match out.write(bytes) {
			Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
			Ok(len) => {
				bytes = &bytes[len..];
				*stuck = false;
			}
			Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
			Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
				let mut poll = libc::pollfd {
					fd: out.as_fd().as_raw_fd(),
					events: libc::POLLOUT,
					revents: 0,
				};
				let timeout = if *stuck { 0 } else { MAX_STALL.as_millis() as libc::c_int };
				if unsafe { libc::poll(&mut poll, 1, timeout) } == 0 {
					*stuck = true;
					return Err(err);
				}
			}
			Err(err) => return Err(err),
		}
	}
	Ok(())
}

/// Forwards `pipe` until the other end of `stopped` is closed, then what is left.
///
/// Does not wait for the end of the pipe to stop: a child process of the server may keep it open.
fn forward(mut pipe: PipeReader, mut out: impl Write + AsFd, stopped: PipeReader) {
	let mut buffer = vec![0; 64 * 1024];
	let mut stuck = false;
	loop {
		let mut polls = [&pipe, &stopped].map(|pipe| libc::pollfd {
			fd: pipe.as_raw_fd(),
			events: libc::POLLIN,
			revents: 0,
		});
		if unsafe { libc::poll(polls.as_mut_ptr(), polls.len() as libc::nfds_t, -1) } < 0 {
			continue;
		}
		let [output, stopping] = polls.map(|poll| poll.revents != 0);
		if !output {
			// Only `stopped` is left: everything has been forwarded
			return;
		}

		// Before the pipe is emptied, for `is_pending`
		WRITING.store(true, Ordering::SeqCst);
		match pipe.read(&mut buffer) {
			Ok(0) => return,
			// Keep emptying the pipe even if nobody reads our output any more, or the server would freeze
			Ok(len) => {
				write_all(&mut out, &buffer[..len], &mut stuck).ok();
				WRITING.store(false, Ordering::SeqCst);
				// A full buffer means that more is waiting
				if len < buffer.len() && !stopping {
					thread::sleep(BATCH_INTERVAL);
				}
			}
			Err(_) => {}
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::crash;
	use std::{env, os::fd::FromRawFd, time::Instant};

	#[test]
	fn forwards_everything_then_stops() {
		let (reader, mut writer) = io::pipe().unwrap();
		let (mut result, out) = io::pipe().unwrap();
		let (stopped, stop) = io::pipe().unwrap();
		let thread = thread::spawn(move || forward(reader, out, stopped));

		writer.write_all(b"before\n").unwrap();
		writer.write_all(b"after\n").unwrap();
		drop(stop);
		// `writer` is still open, as it would be in a child process
		thread.join().unwrap();

		let mut forwarded = String::new();
		result.read_to_string(&mut forwarded).unwrap();
		assert_eq!(forwarded, "before\nafter\n");
	}

	/// Forwards 1 MB, more than the pipes can hold, to `out`.
	fn forward_1_mb(out: PipeWriter) {
		let (reader, mut writer) = io::pipe().unwrap();
		let (stopped, _stop) = io::pipe().unwrap();
		let thread = thread::spawn(move || forward(reader, out, stopped));
		// Would block forever if the thread had stopped
		writer.write_all(&vec![b'x'; 1024 * 1024]).unwrap();
		drop(writer);
		thread.join().unwrap();
	}

	/// Plays the server in `console_of_a_terminal`: prints to stdout and `/dev/tty`, then crashes.
	#[test]
	fn server_in_a_terminal() {
		if env::var_os("IN_A_TERMINAL").is_none() {
			return;
		}
		let mut stdout = io::stdout().as_fd().try_clone_to_owned().map(File::from).unwrap();
		let mut tty = File::options().read(true).write(true).open("/dev/tty").unwrap();
		let is_terminal = |fd: RawFd| unsafe { libc::isatty(fd) == 1 };
		let fds = [libc::STDOUT_FILENO, tty.as_raw_fd()];

		let forwarder = Forwarder::start().unwrap();
		assert!(!fds.iter().any(|fd| is_terminal(*fd)));
		tty.write_all(b"<forwarded>").unwrap();
		drop(forwarder);
		assert!(fds.iter().all(|fd| is_terminal(*fd)));
		stdout.write_all(b"<restored>").unwrap();

		let _forwarder = Forwarder::start().unwrap();
		let _handler = crash::Handler::install();
		tty.write_all(b"<a>").unwrap();
		// Once it has read this, the thread sleeps
		let mut unread: libc::c_int = 1;
		while unread > 0 {
			unsafe { libc::ioctl(tty.as_raw_fd(), libc::FIONREAD, &mut unread) };
		}
		thread::sleep(BATCH_INTERVAL / 5);
		for _ in 0..100 {
			tty.write_all(b"<tty>").unwrap();
			unsafe { libc::write(libc::STDOUT_FILENO, b"<out>".as_ptr().cast(), 5) };
		}
		std::process::abort();
	}

	#[test]
	fn console_of_a_terminal() {
		use std::{
			os::unix::process::CommandExt,
			process::{Command, Stdio},
			ptr,
		};

		let (mut master, mut slave) = (0, 0);
		let opened = unsafe { libc::openpty(&mut master, &mut slave, ptr::null_mut(), ptr::null_mut(), ptr::null_mut()) };
		assert_eq!(opened, 0);
		let (mut master, slave) = unsafe { (File::from_raw_fd(master), OwnedFd::from_raw_fd(slave)) };

		let mut server = Command::new(env::current_exe().unwrap());
		server
			.args(["--exact", "stdout::tests::server_in_a_terminal", "--nocapture"])
			.env("IN_A_TERMINAL", "1")
			.stdin(slave.try_clone().unwrap())
			.stdout(slave)
			.stderr(Stdio::inherit());
		// SAFETY: these functions can be called after a fork
		unsafe {
			server.pre_exec(|| match libc::setsid() != -1 && libc::ioctl(0, libc::TIOCSCTTY, 0) != -1 {
				true => Ok(()),
				false => Err(io::Error::last_os_error()),
			})
		};
		let mut child = server.spawn().unwrap();
		drop(server); // closes our side of the terminal

		// Reading fails once everyone has closed the terminal
		let mut output = Vec::new();
		master.read_to_end(&mut output).ok();
		child.wait().unwrap();
		let output = String::from_utf8_lossy(&output);
		let expected = format!("<forwarded><restored><a>{}", "<tty><out>".repeat(100));
		assert!(output.contains(&expected), "{output}");
	}

	fn non_blocking_pipe() -> (PipeReader, PipeWriter) {
		let (reader, writer) = io::pipe().unwrap();
		assert_eq!(unsafe { libc::fcntl(writer.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK) }, 0);
		(reader, writer)
	}

	#[test]
	fn survives_a_closed_output() {
		let (result, out) = io::pipe().unwrap();
		drop(result);
		forward_1_mb(out);
	}

	#[test]
	fn loses_nothing_if_stdout_is_non_blocking() {
		let (mut result, out) = non_blocking_pipe();
		let thread = thread::spawn(move || forward_1_mb(out));
		// Slower than the server
		thread::sleep(Duration::from_millis(50));
		let mut forwarded = Vec::new();
		result.read_to_end(&mut forwarded).unwrap();
		thread.join().unwrap();
		assert_eq!(forwarded.len(), 1024 * 1024);
	}

	#[test]
	fn waits_again_once_the_output_is_no_longer_stuck() {
		let (mut result, mut out) = non_blocking_pipe();
		let bytes = vec![b'x'; 1024 * 1024];
		let mut stuck = false;
		assert!(write_all(&mut out, &bytes, &mut stuck).is_err());
		assert!(stuck);

		// Makes some room
		result.read_exact(&mut [0; 16 * 1024]).unwrap();
		let reader = thread::spawn(move || result.read_to_end(&mut Vec::new()).unwrap());
		assert!(write_all(&mut out, &bytes, &mut stuck).is_ok());
		assert!(!stuck);
		drop(out);
		assert!(reader.join().unwrap() > bytes.len());
	}

	#[test]
	fn survives_a_non_blocking_output_that_is_stuck() {
		let (_result, out) = non_blocking_pipe();
		let start = Instant::now();
		forward_1_mb(out);
		// It must not wait again for each part of the output
		assert!(start.elapsed() < MAX_STALL * 3);
	}
}
