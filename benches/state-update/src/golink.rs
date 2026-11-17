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
        Self::spawn_test(
            binary,
            "TestDetectorServer",
            &[("DETECTOR_POP", pop), ("DETECTOR_TX", tx)],
        )
    }

    /// The state-update server, on the anchor population and the recorded blocks.
    pub fn spawn_update(binary: &Path, pop: &Path, blocks: &Path) -> Self {
        Self::spawn_test(
            binary,
            "TestStateUpdateServer",
            &[("DETECTOR_POP", pop), ("DETECTOR_BLOCKS", blocks)],
        )
    }

    fn spawn_test(binary: &Path, test: &str, env: &[(&str, &Path)]) -> Self {
        let mut command = Command::new(binary);
        command.args(["-test.run", &format!("^{test}$"), "-test.timeout", "0"]);
        for (name, value) in env {
            command.env(name, value);
        }
        let mut child = command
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
        let ready = loop {
            let line = go.line();
            if line.starts_with("ready") {
                break line;
            }
        };
        println!("Go benchmark: {ready}");
        go
    }

    fn line(&mut self) -> String {
        // The managers log to stdout; the answers are the lines the server marks.
        loop {
            let mut line = String::new();
            self.stdout.read_line(&mut line).expect("a line from Go");
            assert!(!line.is_empty(), "the Go benchmark exited");
            if let Some(answer) = line.strip_prefix("@@ ") {
                return answer.trim_end().to_string();
            }
        }
    }

    /// One command, one answer.
    pub fn ask(&mut self, command: &str) -> String {
        writeln!(self.stdin, "{command}").expect("write to Go");
        self.stdin.flush().expect("flush");
        self.line()
    }

    /// One round of the state-update server: `(round ns, manager errors, one time per transaction)`.
    pub fn round(&mut self) -> (u64, u64, Vec<u64>) {
        let answer = self.ask("round");
        let mut numbers = answer
            .split_whitespace()
            .map(|n| n.parse::<u64>().expect("a number"));
        let (total, errors) = (
            numbers.next().expect("total"),
            numbers.next().expect("errors"),
        );
        (total, errors, numbers.collect())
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
