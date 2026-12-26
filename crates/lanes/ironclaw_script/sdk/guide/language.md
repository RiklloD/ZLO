# The Blood a script needs

## Wrong → right

| Wrong | Right |
|---|---|
| `let mut n = 0` / `const n = 0` | `let n: i64 = 0` |
| `a + " " + b` | `"$a $b"` |
| `"$pr.title"` | `"${pr.title}"` |
| `"costs $5"` | `"costs $$5"` |
| `"line\${x}"` | `"line$${x}"` |
| `x as i64` | `x.to_i64()` |
| `n++` | `n += 1` |
| `text.len` | `text.len()` |
| `if (a && !b) then` | `if a && !b { .. }` |
| `a ? b : c` | `if a { b } else { c }` |
| `x = null` / `Some(x)` / `None` | `Option<T>` with `.Some(x)` and `.None` |
| `std::text::join` | `std.text.join` |
| `use ..` / `import ..` | nothing: write the whole path |
| `xs.map(x => x.n)` / `xs.map(\|x\| x.n)` | `xs.map { x => x.n }` |
| `for (i, x) in xs.enumerate()` | `for i in 0..xs.len() { let x = xs[i] }` |
| `xs.iter().filter(..).collect()` | `xs.filter { x => .. }` |
| `if xs.any { x => x.ok } { .. }` | `let any = xs.any { x => x.ok }`, then `if any { .. }` |
| `try { .. } catch (e) { .. }` | `f() catch { zlo.Failed { message, .. } => .. }` |
| `throw` / `Err(..)` | `fail zlo.Failed { code: "bad", message: "..." }` |
| `/* .. */` | `// ..` |

## Values

`str`, `bool`, `i64`, `u64`, `f64`, `Vec<T>`, `Map<K, V>`, `Set<T>`, `Option<T>`, tuples `(a, b)` with `.0` and `.1`. An empty list needs its type: `let names: Vec<str> = []`.

Whole numbers do not mix: `xs.len().to_i64() + n`. Arithmetic that overflows stops the script, and so does `xs[9]` on a short list. A `u64` below zero is an overflow: compare before you subtract.

## Own or borrow

A loop variable, `xs[i]` and `text[a..b]` only show a value that belongs to something else. To keep one in a list, a map or a struct, add `.clone()`. What a function returned is yours already. `zlo` functions copy what they are given, so nothing given to them needs a clone.

```blood
let kept: Vec<str> = []
for line in text.lines() {
    if line.starts_with("+") { kept.push(line.clone()) }
}
```

`let b = a` moves `a` (texts and lists): write `let b = a.clone()` to use both.

## Control

```blood
if n > 3 && name != "" { .. } else if done { .. } else { .. }
for i in 0..10 { .. }        // 0 to 9
for x in xs { if skip { continue }; if found { break } }
while n < 5 { n += 1 }
match state {
    "open" | "new" => zlo.say("waiting"),
    "closed" => { zlo.say("done") }
    _ => {}
}
let label = if n == 1 { "one" } else { "many" }
```

## Option and failure

```blood
if map.lookup("ada") is .Some(age) { .. }
let .Some(age) = map.lookup("ada") else { return }
let age: i64 = map.lookup("ada") ?? 0
let n: i64 = std.num.parse_i64(text) ?? 0      // `??` also covers a failure
let n: i64 = std.num.parse_i64(text)?          // or give up
```

`get`, `find`, `pop`, `split_once` and `strip_prefix` fail when there is nothing: end them in `?` or `?? fallback`.

## Texts

`.len()` (bytes) `.trim()` `.lines()` `.split(",")` `.contains(s)` `.starts_with(s)` `.ends_with(s)` `.replace(a, b)` `.is_empty()`, `text.find("x") ?? text.len()`, `text[0..5]` (stops the script when it cuts a character in two), `std.text.lower(s)`, `std.text.join(parts, ", ")`. Add to a text with `s.push("more")`. Quotes inside: `"say \"hi\""` or `r#"say "hi""#`; `r"$HOME"` keeps the dollar.

## Lists and maps

```blood
let xs: Vec<i64> = [3, 1, 2]
xs.push(4)
xs.sort()
rows.sort_by { a, b => b.int("stars").cmp(a.int("stars")) }   // largest first
let titles = rows.map { r => r.str("title") }
let count: Map<str, i64> = Map.new<str, i64>()
count.insert(name.clone(), (count.lookup(name) ?? 0) + 1)
for key in count.keys() { zlo.say("$key: ${count.lookup(key) ?? 0}") }
```

A closure may read what is around it. It cannot use `?`.

## A full file: your own functions and types

A script with its own `fn run()` is compiled as it is. Write the line of `run` with `needs` and at least one entry in `fails`, exactly like this; a function that calls `zlo` needs the same two clauses.

```blood
fn stars(repo: str) -> i64 needs { zlo.Host } fails { zlo.Failed } {
    zlo.get_json("https://api.github.com/repos/$repo")?.int("stargazers_count")
}

pub fn run() needs { zlo.Host } fails { zlo.Failed } {
    zlo.out(stars("anomalyco/blood")?)
}
```

The last expression of a function is its value. Parameters are read-only unless `mut` (`fn add(mut xs: Vec<str>)`, called `add(mut names)`). `fails` lists what a `?` inside may raise: `zlo.Failed`, `std.NotFound`, `std.Malformed`, `std.Overflow`, `std.DivByZero`, `std.json.Bad`. In a script without `fn run()` all six are there already.

There is no file, network, environment or clock access but through `zlo`. ZLO refuses a script with `fn main`, `extern`, `std.os`, `std.rt`, `std.ffi`, `std.Unsafe`, or a `namespace` other than `script` (leave that line out).
