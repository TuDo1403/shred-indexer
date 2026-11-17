//! The Go benchmark as a child process: one line in, one line out, the time taken inside the child.

use std::{
    io::{BufRead, BufReader, Write},
    path::Path,
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
};

pub struct Go {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

impl Go {
    /// Starts the compiled test binary on a population and the price transaction, and waits until it has
    /// loaded them.
    pub fn spawn(binary: &Path, pop: &Path, tx: &Path) -> Self {
        let mut child = Command::new(binary)
            .args(["-test.run", "^TestDetectorServer$", "-test.timeout", "0"])
            .env("DETECTOR_POP", pop)
            .env("DETECTOR_TX", tx)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .expect("the Go test binary");
        let stdin = child.stdin.take().expect("stdin");
        let stdout = BufReader::new(child.stdout.take().expect("stdout"));
        let mut go = Self {
            child,
            stdin,
            stdout,
        };
        assert_eq!(go.line(), "ready", "the Go benchmark did not start");
        go
    }

    fn line(&mut self) -> String {
        let mut line = String::new();
        self.stdout.read_line(&mut line).expect("a line from Go");
        assert!(!line.is_empty(), "the Go benchmark exited");
        line.trim_end().to_string()
    }

    /// One command, one answer.
    pub fn ask(&mut self, command: &str) -> String {
        writeln!(self.stdin, "{command}").expect("write to Go");
        self.stdin.flush().expect("flush");
        self.line()
    }

    /// A command whose answer is a number of nanoseconds.
    pub fn ns(&mut self, command: &str) -> u64 {
        let answer = self.ask(command);
        answer
            .split_whitespace()
            .next()
            .and_then(|n| n.parse().ok())
            .unwrap_or_else(|| panic!("{answer}"))
    }

    /// The flagged units for the markets of the transaction, as `cross owner action` and
    /// `isolated owner market action` lines.
    pub fn flags(&mut self) -> Vec<String> {
        self.flags_of("flags")
    }

    /// The flagged units of a full pass.
    pub fn flags_all(&mut self) -> Vec<String> {
        self.flags_of("flags all")
    }

    fn flags_of(&mut self, command: &str) -> Vec<String> {
        writeln!(self.stdin, "{command}").expect("write to Go");
        self.stdin.flush().expect("flush");
        let mut lines = Vec::new();
        loop {
            let line = self.line();
            if line == "end" {
                return lines;
            }
            lines.push(line);
        }
    }
}

impl Drop for Go {
    fn drop(&mut self) {
        let _ = writeln!(self.stdin, "quit");
        let _ = self.child.wait();
    }
}
