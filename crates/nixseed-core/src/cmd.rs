//! Helpers for running external programs with useful error messages.

use std::io::Write;
use std::process::{Command, Output, Stdio};

use anyhow::{Context, Result, bail};

/// Upper bound on how much captured stderr is embedded into an error message.
const STDERR_TAIL_BYTES: usize = 4096;

pub trait CommandExt {
    /// Runs to completion with stdout/stderr captured; non-zero exit is an error.
    fn output_checked(&mut self) -> Result<Output>;
    /// Like [`CommandExt::output_checked`], returning stdout as (lossy) UTF-8.
    fn stdout_checked(&mut self) -> Result<String>;
    /// Runs to completion with inherited stdio; non-zero exit is an error.
    fn status_checked(&mut self) -> Result<()>;
    /// Like [`CommandExt::output_checked`], feeding `input` on stdin.
    fn input_checked(&mut self, input: &[u8]) -> Result<Output>;
}

impl CommandExt for Command {
    fn output_checked(&mut self) -> Result<Output> {
        let output = self
            .output()
            .with_context(|| format!("failed to spawn `{}`", describe(self)))?;
        check(self, output)
    }

    fn input_checked(&mut self, input: &[u8]) -> Result<Output> {
        let mut child = self
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .with_context(|| format!("failed to spawn `{}`", describe(self)))?;
        let mut stdin = child.stdin.take().expect("stdin is piped");
        // Written concurrently, so a chatty child cannot deadlock us.
        let (written, output) = std::thread::scope(|s| {
            let writer = s.spawn(move || stdin.write_all(input));
            let output = child.wait_with_output();
            (writer.join().expect("stdin writer panicked"), output)
        });
        // The child's own failure explains a broken pipe, so it comes first.
        let output = check(self, output?)?;
        written.with_context(|| format!("writing to `{}`", describe(self)))?;
        Ok(output)
    }

    fn stdout_checked(&mut self) -> Result<String> {
        let output = self.output_checked()?;
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }

    fn status_checked(&mut self) -> Result<()> {
        let status = self
            .status()
            .with_context(|| format!("failed to spawn `{}`", describe(self)))?;
        if !status.success() {
            bail!("`{}` failed ({status})", describe(self));
        }
        Ok(())
    }
}

fn check(cmd: &Command, output: Output) -> Result<Output> {
    if !output.status.success() {
        bail!(
            "`{}` failed ({}): {}",
            describe(cmd),
            output.status,
            stderr_tail(&output.stderr)
        );
    }
    Ok(output)
}

/// Runs `a | b | ... | z` and returns the last stage's captured output. A
/// failing earlier stage is reported first, as it is usually the root cause.
pub fn pipeline(stages: &mut [&mut Command]) -> Result<Output> {
    let (last, producers) = stages.split_last_mut().context("empty pipeline")?;
    let mut children = Vec::new();
    let mut upstream = None;
    for stage in producers.iter_mut() {
        if let Some(stdout) = upstream.take() {
            stage.stdin(Stdio::from(stdout));
        }
        let mut child = stage
            .stdout(Stdio::piped())
            .spawn()
            .with_context(|| format!("failed to spawn `{}`", describe(stage)))?;
        upstream = child.stdout.take();
        children.push((describe(stage), child));
    }
    if let Some(stdout) = upstream {
        last.stdin(Stdio::from(stdout));
    }
    let consumed = last.output_checked();
    for (description, mut child) in children {
        let status = child.wait()?;
        if !status.success() {
            bail!("`{description}` failed ({status})");
        }
    }
    consumed
}

/// Renders a command line for diagnostics.
pub fn describe(cmd: &Command) -> String {
    std::iter::once(cmd.get_program())
        .chain(cmd.get_args())
        .map(|s| shell_quote(&s.to_string_lossy()))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Quotes `s` for safe interpolation into a POSIX shell command line.
pub fn shell_quote(s: &str) -> String {
    let safe = !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"@%+=:,./-_".contains(&b));
    if safe {
        s.to_owned()
    } else {
        format!("'{}'", s.replace('\'', r"'\''"))
    }
}

fn stderr_tail(stderr: &[u8]) -> String {
    let start = stderr.len().saturating_sub(STDERR_TAIL_BYTES);
    String::from_utf8_lossy(&stderr[start..]).trim().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quotes_only_when_needed() {
        assert_eq!(shell_quote("abc/def-1.2"), "abc/def-1.2");
        assert_eq!(shell_quote(""), "''");
        assert_eq!(shell_quote("a b"), "'a b'");
        assert_eq!(shell_quote("it's"), r"'it'\''s'");
    }

    #[test]
    fn pipes_and_reports_producer_failure() {
        let out = pipeline(&mut [
            Command::new("printf").arg("b\\na\\nb\\n"),
            Command::new("sort").arg("-u"),
            Command::new("wc").arg("-l"),
        ])
        .unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "2");
        let err =
            pipeline(&mut [&mut Command::new("false"), &mut Command::new("cat")]).unwrap_err();
        assert!(err.to_string().contains("false"), "{err}");
    }

    #[test]
    fn feeds_stdin() {
        let out = Command::new("wc")
            .arg("-c")
            .input_checked(&[b'x'; 300_000])
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "300000");
    }

    #[test]
    fn failing_command_reports_stderr() {
        let err = Command::new("sh")
            .args(["-c", "echo boom >&2; exit 3"])
            .output_checked()
            .unwrap_err()
            .to_string();
        assert!(err.contains("boom"), "{err}");
        assert!(err.contains("sh -c"), "{err}");
    }
}
