//! What a shell command is for, in words anybody reads: a person with ten
//! things going on wants to know that the tests run, not how they are called.
//! The command itself stands in its thread, and in an approval.

/// What `line` does. Several commands in one line are told by the one that
/// says most: whoever builds also lists a folder on the way.
pub(super) fn in_words(line: &str) -> String {
    let mut best: Option<Meaning> = None;
    for part in parts(line) {
        let Some(meaning) = Meaning::of(&part) else {
            continue;
        };
        if best.as_ref().is_none_or(|b| meaning.weight > b.weight) {
            best = Some(meaning);
        }
    }
    best.map_or_else(|| "Running a command".into(), |best| best.words)
}

struct Meaning {
    /// How much it says next to the others of its line.
    weight: u8,
    words: String,
}

/// The commands of `line`, without the shell that wraps them.
fn parts(line: &str) -> Vec<Vec<String>> {
    let line = line.trim();
    // `bash -lc "…"`, on Windows `"C:\…\pwsh.exe" -Command "…"`: what is run
    // is inside.
    let program = match line.strip_prefix('"') {
        Some(quoted) => quoted.split_once('"'),
        None => line.split_once(' '),
    };
    if let Some((first, rest)) = program
        && is_shell(first)
        && let Some((flag, inner)) = rest.trim_start().split_once(' ')
        && ((flag.starts_with('-') && flag.ends_with('c')) || flag.eq_ignore_ascii_case("-command"))
    {
        return parts(inner.trim().trim_matches(['"', '\'']));
    }
    let mut all = vec![Vec::new()];
    for (n, line) in line.lines().enumerate() {
        // Past the opening of a script written in place comes its text.
        if n > 0
            && all
                .iter()
                .flatten()
                .any(|word: &String| word.starts_with("<<"))
        {
            break;
        }
        all.push(Vec::new());
        for word in line.split_whitespace() {
            let ends = word.ends_with(';');
            if matches!(word, "&&" | "||" | "|" | ";" | "&") {
                all.push(Vec::new());
                continue;
            }
            if let Some(last) = all.last_mut() {
                last.push(word.trim_end_matches(';').to_string());
            }
            if ends {
                all.push(Vec::new());
            }
        }
    }
    all.retain(|words| !words.is_empty());
    all
}

/// Whether `program`, as written, is a shell.
fn is_shell(program: &str) -> bool {
    let name = program.rsplit(['/', '\\']).next().unwrap_or(program);
    let name = name.to_ascii_lowercase();
    let name = name.strip_suffix(".exe").unwrap_or(&name);
    matches!(name, "bash" | "sh" | "zsh" | "pwsh" | "powershell")
}

/// Said before a command and part of none: `sudo`, `timeout 60`, `FOO=1`.
fn bare(words: &[String]) -> &[String] {
    let mut rest = words;
    while let Some(first) = rest.first() {
        let set = first.split_once('=').is_some_and(|(name, _)| {
            !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        });
        rest = match first.as_str() {
            _ if set => &rest[1..],
            "sudo" | "env" | "nohup" | "time" | "exec" | "command" | "npx" | "bunx" | "xargs" => {
                &rest[1..]
            }
            "timeout" | "nice" | "ionice" => {
                let own =
                    |w: &&String| w.starts_with('-') || w.starts_with(|c: char| c.is_ascii_digit());
                let taken = rest[1..].iter().take_while(own).count();
                &rest[1 + taken..]
            }
            _ => break,
        };
    }
    rest
}

impl Meaning {
    fn of(words: &[String]) -> Option<Self> {
        let words = bare(words);
        let program = words.first()?.rsplit('/').next()?.to_lowercase();
        let rest: Vec<&str> = words[1..].iter().map(String::as_str).collect();
        // The first word after the program that is no option.
        let what = rest.iter().find(|w| !w.starts_with(['-', '+'])).copied();
        let what = what.unwrap_or_default();
        let any = |list: &[&str]| rest.iter().any(|w| list.contains(w));
        let tests = |w: &&str| {
            let last = w.rsplit([':', '/']).next().unwrap_or(w);
            matches!(last, "test" | "tests" | "nextest" | "unittest" | "e2e")
        };
        let say = |weight, words: &str| {
            Some(Self {
                weight,
                words: words.to_string(),
            })
        };
        match program.as_str() {
            "pytest" | "jest" | "vitest" | "phpunit" | "rspec" | "ctest" | "playwright" => {
                say(9, "Running the tests")
            }
            "cargo" | "npm" | "pnpm" | "yarn" | "bun" | "go" | "make" | "just" | "dotnet"
            | "mix" | "swift" | "gradle" | "gradlew" | "mvn" | "uv" | "python" | "python3"
            | "deno"
                if rest.iter().any(tests) =>
            {
                say(9, "Running the tests")
            }
            "git" => match what {
                "push" => say(8, "Sending its work off"),
                "commit" | "add" | "stash" | "tag" => say(7, "Saving its work"),
                "clone" | "pull" | "fetch" => say(5, "Fetching the project"),
                "merge" | "rebase" | "cherry-pick" => say(6, "Bringing changes together"),
                "status" | "diff" | "log" | "show" | "blame" => say(2, "Looking at what changed"),
                _ => say(2, "Looking after its files"),
            },
            "gh" | "glab" if any(&["create"]) && any(&["pr", "mr"]) => {
                say(8, "Proposing its changes")
            }
            "cargo" | "npm" | "pnpm" | "yarn" | "bun" | "uv" | "pip" | "pip3" | "brew" | "apt"
            | "apt-get" | "dnf" | "poetry"
                if matches!(
                    what,
                    "install" | "i" | "ci" | "add" | "sync" | "update" | "upgrade"
                ) =>
            {
                say(6, "Installing what it needs")
            }
            "tsc" | "eslint" | "prettier" | "ruff" | "black" | "mypy" | "rustfmt" | "clippy" => {
                say(6, "Checking its work")
            }
            "cargo" if matches!(what, "check" | "clippy" | "fmt") => say(6, "Checking its work"),
            "npm" | "pnpm" | "yarn" | "bun" | "just" | "make"
                if any(&["lint", "check", "typecheck", "format"]) =>
            {
                say(6, "Checking its work")
            }
            "make" | "cmake" | "ninja" | "xcodebuild" | "gradle" | "gradlew" | "mvn" | "vite"
            | "webpack" => say(7, "Building it"),
            "cargo" | "npm" | "pnpm" | "yarn" | "bun" | "go" | "docker" | "podman" | "swift"
            | "dotnet"
                if any(&["build"]) =>
            {
                say(7, "Building it")
            }
            "curl" | "wget" | "http" | "https" => {
                let url = rest.iter().find(|w| w.contains("://"));
                let from = url.map(|url| super::host(url.trim_matches(['"', '\'']).to_string()));
                match from.filter(|host| !host.is_empty() && !host.starts_with('$')) {
                    Some(host) => say(5, &format!("Fetching from {host}")),
                    None => say(5, "Fetching something"),
                }
            }
            "pdftotext" | "pandoc" | "pdflatex" | "xelatex" | "latexmk" | "typst" | "soffice"
            | "libreoffice" | "qpdf" | "pdftoppm" => say(6, "Working on a document"),
            "magick" | "convert" | "identify" | "exiftool" | "inkscape" => {
                say(6, "Working on a picture")
            }
            "ffmpeg" | "ffprobe" | "yt-dlp" => say(6, "Working on a recording"),
            "ssh" | "scp" | "rsync" => say(5, "Working with another computer"),
            "sleep" | "wait" => say(1, "Waiting a moment"),
            "sed" | "perl" if any(&["-i", "-pi", "-i.bak"]) => say(4, "Editing files"),
            "tee" | "patch" => say(4, "Editing files"),
            "ls" | "cat" | "head" | "tail" | "less" | "sed" | "awk" | "rg" | "grep" | "egrep"
            | "find" | "fd" | "tree" | "wc" | "sort" | "uniq" | "cut" | "stat" | "file" | "du"
            | "df" | "jq" | "bat" | "diff" | "realpath" => say(3, "Looking through files"),
            "cp" | "mv" | "rm" | "mkdir" | "rmdir" | "touch" | "chmod" | "ln" | "tar" | "zip"
            | "unzip" | "gzip" => say(4, "Sorting files"),
            "python" | "python3" | "node" | "ruby" | "perl" | "deno" | "rscript" | "r"
            | "julia" | "php" | "uv" | "sqlite3" | "psql" | "duckdb" => say(5, "Working it out"),
            // Said on the way to something else.
            "cd" | "echo" | "printf" | "true" | "false" | "export" | "set" | "source" | "."
            | "pwd" | "which" | "date" | "test" | "[" | "kill" | "for" | "while" | "do"
            | "done" | "if" | "then" | "fi" => None,
            name => {
                let plain = name.len() <= 24
                    && name.starts_with(|c: char| c.is_ascii_alphabetic())
                    && name
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c));
                plain.then(|| Self {
                    weight: 5,
                    words: format!("Running {name}"),
                })
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::in_words;

    #[test]
    fn a_command_is_told_by_what_it_is_for() {
        for (line, words) in [
            ("cargo test --lib", "Running the tests"),
            (
                "cd app && RUST_LOG=off timeout 60 npm run test:e2e",
                "Running the tests",
            ),
            ("bash -lc \"pytest -q | tail -5\"", "Running the tests"),
            (
                r#""C:\Program Files\PowerShell\7\pwsh.exe" -Command 'pytest -q'"#,
                "Running the tests",
            ),
            ("ls -la; cat notes.md | head -20", "Looking through files"),
            ("rg -n 'fn main' src | wc -l", "Looking through files"),
            ("mkdir -p out && cp a.pdf out/", "Sorting files"),
            ("git add -A && git commit -m 'Chapter 3'", "Saving its work"),
            ("git push origin main", "Sending its work off"),
            ("git diff --stat", "Looking at what changed"),
            ("npm install", "Installing what it needs"),
            ("cargo clippy --all", "Checking its work"),
            ("npm run build", "Building it"),
            ("python3 - <<'E'\nimport os\nrm = 1\nE", "Working it out"),
            (
                "curl -s https://api.example.com/v1/x | jq .",
                "Fetching from api.example.com",
            ),
            ("pandoc thesis.md -o thesis.pdf", "Working on a document"),
            ("sleep 30; echo ok", "Waiting a moment"),
            ("./scripts/backtest.sh --year 2025", "Running backtest.sh"),
            ("echo hello", "Running a command"),
            ("$(weird) [redacted]", "Running a command"),
            ("", "Running a command"),
        ] {
            assert_eq!(in_words(line), words, "{line}");
        }
    }
}
