//! End-to-end tests that drive the compiled `sush` binary.

use std::env;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

const BIN: &str = env!("CARGO_BIN_EXE_sush");
static NEXT_DIR: AtomicU64 = AtomicU64::new(0);

struct Sandbox {
    dir: PathBuf,
}

impl Sandbox {
    fn new() -> Self {
        let id = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
        let dir = env::temp_dir().join(format!(
            "sush-cli-test-{}-{id}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|duration| duration.as_nanos())
                .unwrap_or(0)
        ));
        fs::create_dir_all(&dir).unwrap();
        Self { dir }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.join(name)
    }

    fn write(&self, name: &str, contents: &str) -> PathBuf {
        let path = self.path(name);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(&path, contents).unwrap();
        path
    }

    fn quote_path(&self, name: &str) -> String {
        quote(self.path(name).to_str().unwrap())
    }

    fn command(&self) -> Command {
        let mut command = Command::new(BIN);
        command
            .current_dir(&self.dir)
            .env("HOME", &self.dir)
            .env("SUSH_RC", self.path("__no_rc__"))
            .env("SUSH_HISTORY", self.path("__unused_history__"));
        command
    }

    fn run(&self, script: &str) -> Output {
        let mut command = self.command();
        command.arg("-c").arg(script);
        command.output().unwrap()
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

fn quoted_bin() -> String {
    quote(BIN)
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn stdout(output: &Output) -> String {
    text(&output.stdout)
}

fn stderr(output: &Output) -> String {
    text(&output.stderr)
}

#[track_caller]
fn assert_code(output: &Output, expected: i32) {
    assert_eq!(
        output.status.code(),
        Some(expected),
        "unexpected status\nstdout:\n{}\nstderr:\n{}",
        stdout(output),
        stderr(output)
    );
}

#[track_caller]
fn assert_success(output: &Output) {
    assert_code(output, 0);
}

#[test]
fn echoes_quoted_and_escaped_text() {
    let sandbox = Sandbox::new();
    let output = sandbox.run(
        r#"echo hello world
x="a b"
echo "$x"
echo $x
echo '$x'
echo "literal \" quote"
printf '<%s>\n' "one two" 'three four'
printf 'a\tb\n'"#,
    );
    assert_success(&output);
    assert_eq!(
        stdout(&output),
        "hello world\na b\na b\n$x\nliteral \" quote\n<one two>\n<three four>\na\tb\n"
    );
    assert!(stderr(&output).is_empty());
}

#[test]
fn expands_parameters_and_arithmetic() {
    let sandbox = Sandbox::new();
    let mut command = sandbox.command();
    command
        .arg("-c")
        .arg(
            r#"name=world
echo "hello ${name}"
echo "${missing:-fallback} / ${missing:+unused}"
echo "${#name} ${name%ld} ${name#wo}"
echo "$((2 + 3 * 4)) $((10 / 2)) $((missing + 1))"
n=4
echo "$((n += 3)) $n"
echo "$0|$#|$1|$2|$3"
printf '<%s>' "$@"
echo"#,
        )
        .arg("sush")
        .arg("a b")
        .arg("c");
    let output = command.output().unwrap();
    assert_success(&output);
    assert_eq!(
        stdout(&output),
        "hello world\nfallback / \n5 wor rld\n14 5 1\n7 7\nsush|2|a b|c|\n<a b><c>\n"
    );
}

#[test]
fn performs_pathname_expansion() {
    let sandbox = Sandbox::new();
    sandbox.write("alpha.txt", "a");
    sandbox.write("beta.txt", "b");
    sandbox.write(".hidden.txt", "h");
    sandbox.write("sub/gamma.txt", "g");
    let output = sandbox.run(
        r#"printf '<%s>\n' *.txt
printf '[%s]\n' "*.txt"
printf '(%s)\n' nomatch-*.xyz
printf '{%s}\n' sub/*.txt"#,
    );
    assert_success(&output);
    let separator = std::path::MAIN_SEPARATOR;
    assert_eq!(
        stdout(&output),
        format!("<alpha.txt>\n<beta.txt>\n[*.txt]\n(nomatch-*.xyz)\n{{sub{separator}gamma.txt}}\n")
    );
}

#[test]
fn executes_pipelines_and_reports_status() {
    let sandbox = Sandbox::new();
    let bin = quoted_bin();
    let script = format!(
        r#"echo "from-pipe" | {bin} -c 'read -r line; echo "got:$line"'
false | true
echo "last=$?"
set -o pipefail
false | true
echo "pf=$?"
true | false
echo "tf=$?"
false || echo "or=$?"
true && echo and-ok
! false
echo "neg=$?"
"#
    );
    let output = sandbox.run(&script);
    assert_success(&output);
    assert_eq!(
        stdout(&output),
        "got:from-pipe\nlast=0\npf=1\ntf=1\nor=1\nand-ok\nneg=0\n"
    );
}

#[test]
fn handles_redirections_and_standard_streams() {
    let sandbox = Sandbox::new();
    let output = sandbox.run(
        r#"echo first > data.txt
echo second >> data.txt
{ read -r a; read -r b; } < data.txt
echo "$a-$b" > result.txt
{ echo out; echo err >&2; } &> both.txt
{ echo combined-out; echo combined-err >&2; } > combined.txt 2>&1
echo direct-err >&2
echo hidden-output > hidden.txt"#,
    );
    assert_success(&output);
    assert!(stdout(&output).is_empty());
    assert_eq!(stderr(&output), "direct-err\n");
    assert_eq!(
        fs::read_to_string(sandbox.path("result.txt")).unwrap(),
        "first-second\n"
    );
    assert_eq!(
        fs::read_to_string(sandbox.path("both.txt")).unwrap(),
        "out\nerr\n"
    );
    assert_eq!(
        fs::read_to_string(sandbox.path("combined.txt")).unwrap(),
        "combined-out\ncombined-err\n"
    );
}

#[test]
fn executes_functions_aliases_and_control_flow() {
    let sandbox = Sandbox::new();
    let output = sandbox.run(
        r#"greet() { echo "hi $1"; return 3; }
greet world
echo "rc=$?"
alias say='echo alias-value'
say works
f() { for x in "$@"; do echo "[$x]"; done; }
f "a b" c
if false; then echo no; elif true; then echo yes; else echo no; fi
i=0
while [ "$i" -lt 3 ]; do
  i=$((i + 1))
  if [ "$i" -eq 2 ]; then continue; fi
  echo "w$i"
done
for v in 1 2 3; do
  if [ "$v" -eq 2 ]; then break; fi
  echo "f$v"
done
case "abc" in
  a*) echo case-yes ;;
  *) echo case-no ;;
esac"#,
    );
    assert_success(&output);
    assert_eq!(
        stdout(&output),
        "hi world\nrc=3\nalias-value works\n[a b]\n[c]\nyes\nw1\nw3\nf1\ncase-yes\n"
    );
}

#[test]
fn exports_functions_and_aliases_to_pipeline_stages() {
    let sandbox = Sandbox::new();
    let bin = quoted_bin();
    let script = format!(
        r#"f() {{ echo "func:$1"; }}
alias av='echo alias-stage'
f "a b" | {bin} -c 'read -r line; echo "read:$line"'
av | {bin} -c 'read -r line; echo "read:$line"'"#
    );
    let output = sandbox.run(&script);
    assert_success(&output);
    assert_eq!(stdout(&output), "read:func:a b\nread:alias-stage\n");
}

#[test]
fn reads_lines_and_formats_output() {
    let sandbox = Sandbox::new();
    sandbox.write("input.txt", "one line\ntwo  three  four\n");
    let output = sandbox.run(
        r#"{ read -r first; read -r a b; } < input.txt
echo "$first|$a|$b"
printf '%05d|%s|%x|%q\n' 42 "hi there" 255 "a b"
printf '<%s>' a b c
echo
if [ -n "$first" ] && [ "$a" = "two" ]; then echo test-ok; fi
test 3 -gt 2 && echo gt-ok
[ ! -e missing-file ] && echo no-file"#,
    );
    assert_success(&output);
    assert_eq!(
        stdout(&output),
        "one line|two|three four\n00042|hi there|ff|'a b'\n<a><b><c>\ntest-ok\ngt-ok\nno-file\n"
    );
}

#[test]
fn sources_files_and_evaluates_text() {
    let sandbox = Sandbox::new();
    let library = sandbox.write(
        "lib.sush",
        "sourced=yes\necho \"source:$1\"\nreturn 5\necho never\n",
    );
    let script = format!(
        r#"source {} arg1
echo "source-rc=$? sourced=$sourced"
eval 'x=7; echo "eval:$((x + 1))"'
command -v echo
command -v definitely_missing_xyz
echo "missing=$?"
command -v eval"#,
        quote(library.to_str().unwrap())
    );
    let output = sandbox.run(&script);
    assert_success(&output);
    assert_eq!(
        stdout(&output),
        "source:arg1\nsource-rc=5 sourced=yes\neval:8\necho\nmissing=1\neval\n"
    );
}

#[test]
fn reports_exit_codes_and_failures() {
    let sandbox = Sandbox::new();
    let output = sandbox.run("exit 7");
    assert_code(&output, 7);

    let output = sandbox.run("true; false");
    assert_code(&output, 1);

    let output = sandbox.run("false; echo after");
    assert_success(&output);
    assert_eq!(stdout(&output), "after\n");

    let output = sandbox.run("set -e; echo before; false; echo after");
    assert_code(&output, 1);
    assert_eq!(stdout(&output), "before\n");

    let output =
        sandbox.run("set -e; false || echo fallback; echo still; true && false; echo after");
    assert_code(&output, 1);
    assert_eq!(stdout(&output), "fallback\nstill\n");

    let output = sandbox.run("echo hi >");
    assert_code(&output, 2);
    assert!(
        stderr(&output).contains("syntax error"),
        "{}",
        stderr(&output)
    );

    let output = sandbox.run("definitely_missing_xyz");
    assert_code(&output, 127);
    assert!(
        stderr(&output).contains("command not found"),
        "{}",
        stderr(&output)
    );

    let output = sandbox.run("return 5");
    assert_code(&output, 1);
    assert!(stderr(&output).contains("return:"), "{}", stderr(&output));
}

#[test]
fn runs_external_programs() {
    let sandbox = Sandbox::new();
    let bin = quoted_bin();
    let script = format!(
        r#"{bin} -c 'echo external-ok'
echo "status=$?"
{bin} -c 'exit 5'
echo "status=$?""#
    );
    let output = sandbox.run(&script);
    assert_success(&output);
    assert_eq!(stdout(&output), "external-ok\nstatus=0\nstatus=5\n");
}

#[test]
fn tracks_and_waits_for_background_jobs() {
    let sandbox = Sandbox::new();
    let marker = sandbox.quote_path("marker.txt");
    let script = format!(
        r#"while [ ! -f {marker} ]; do :; done &
bg=$!
jobs
: > {marker}
wait "$bg"
echo "wait=$?"
echo "bg-set=${{bg:+yes}}""#
    );
    let output = sandbox.run(&script);
    assert_success(&output);
    let output_text = stdout(&output);
    assert!(
        output_text.contains("[1]"),
        "jobs output missing:\n{output_text}"
    );
    assert!(
        output_text.contains("Running"),
        "jobs output did not report a running job:\n{output_text}"
    );
    assert!(
        output_text.ends_with("wait=0\nbg-set=yes\n"),
        "unexpected output:\n{output_text}"
    );
}

fn run_interactive(
    sandbox: &Sandbox,
    extra_args: &[&str],
    input: &str,
    rc: Option<&Path>,
    history: Option<&Path>,
) -> Output {
    let mut command = sandbox.command();
    command.arg("-i").args(extra_args);
    if let Some(rc) = rc {
        command.env("SUSH_RC", rc);
    }
    if let Some(history) = history {
        command.env("SUSH_HISTORY", history);
    }
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn().unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(input.as_bytes())
        .unwrap();
    child.wait_with_output().unwrap()
}

#[test]
fn handles_interactive_mode_with_rc_and_history() {
    let sandbox = Sandbox::new();
    let rc = sandbox.write("sushrc", "echo rc-loaded\n");
    let history = sandbox.path("history");
    let input = "echo hello\nif true; then\necho multi\nfi\nhistory\nexit 4\n";
    let output = run_interactive(&sandbox, &[], input, Some(&rc), Some(&history));
    assert_code(&output, 4);
    let output_text = stdout(&output);
    assert!(output_text.contains("rc-loaded\n"), "{output_text}");
    assert!(output_text.contains("hello\n"), "{output_text}");
    assert!(output_text.contains("multi\n"), "{output_text}");
    assert!(output_text.contains("echo hello"), "{output_text}");
    let saved = fs::read_to_string(&history).unwrap();
    assert!(saved.contains("echo hello"), "{saved}");
    assert!(saved.contains("if true; then"), "{saved}");
    assert!(saved.contains("exit 4"), "{saved}");

    let history_no_rc = sandbox.path("history-no-rc");
    let output = run_interactive(
        &sandbox,
        &["--norc"],
        "echo hi\nexit\n",
        Some(&rc),
        Some(&history_no_rc),
    );
    assert_success(&output);
    let output_text = stdout(&output);
    assert!(!output_text.contains("rc-loaded"), "{output_text}");
    assert!(output_text.contains("hi\n"), "{output_text}");
}

#[test]
fn runs_script_files_and_standard_input() {
    let sandbox = Sandbox::new();
    let script = sandbox.write(
        "script.sush",
        "\u{feff}#!/usr/bin/env sush\necho \"argc=$#\"\necho \"one=$1\"\nexit 3\n",
    );
    let mut command = sandbox.command();
    command.arg(&script).arg("a b").arg("c");
    let output = command.output().unwrap();
    assert_code(&output, 3);
    assert_eq!(stdout(&output), "argc=2\none=a b\n");

    let commands = sandbox.write("commands.sush", "echo from-stdin\nexit 2\n");
    let mut command = sandbox.command();
    command
        .stdin(Stdio::from(fs::File::open(&commands).unwrap()))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let output = command.output().unwrap();
    assert_code(&output, 2);
    assert_eq!(stdout(&output), "from-stdin\n");

    let positional = sandbox.write("positional.sush", "echo \"argc=$# one=$1\"\n");
    let mut command = sandbox.command();
    command
        .arg("-s")
        .arg("alpha")
        .arg("beta")
        .stdin(Stdio::from(fs::File::open(&positional).unwrap()))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let output = command.output().unwrap();
    assert_success(&output);
    assert_eq!(stdout(&output), "argc=2 one=alpha\n");
}

#[test]
fn parses_complex_command_substitutions() {
    let sandbox = Sandbox::new();
    let output = sandbox.run(
        r#"x=$(case abc in a*) echo one;; *) echo other;; esac)
echo "$x"
echo "$(echo "a)b")"
echo "$(echo "a)b" # ) is inside a comment
)"
echo "$( (echo nested) )"
y=${missing:-$(echo fallback)}
echo "$y"
f() { echo function-inside; }
echo "$(f)""#,
    );
    assert_success(&output);
    assert_eq!(
        stdout(&output),
        "one\na)b\na)b\nnested\nfallback\nfunction-inside\n"
    );
}

#[test]
fn prints_help_and_program_version() {
    let version = Command::new(BIN).arg("--version").output().unwrap();
    assert_success(&version);
    assert!(stdout(&version).starts_with("sush "));

    let help = Command::new(BIN).arg("--help").output().unwrap();
    assert_success(&help);
    let help_text = stdout(&help);
    assert!(help_text.contains("Usage:"), "{help_text}");
    assert!(help_text.contains("--norc"), "{help_text}");
}

#[test]
fn traces_commands_and_prints_builtin_help() {
    let sandbox = Sandbox::new();
    let output = sandbox.run("set -x\necho traced\nset +x\necho done\nhelp echo\n");
    assert_success(&output);
    assert_eq!(
        stdout(&output),
        "traced\ndone\necho: write arguments and a newline to standard output\n"
    );
    let errors = stderr(&output);
    assert!(errors.contains("+ echo traced"), "{errors}");
    assert!(errors.contains("+ set +x"), "{errors}");
}
