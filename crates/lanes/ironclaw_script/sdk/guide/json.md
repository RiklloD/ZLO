# JSON

`zlo.Json` is any JSON value. Reading never fails and always gives you a value of your own.

## Read

For `let j = zlo.parse(r#"{"name":"Ada","age":36,"tags":["a","b"],"home":{"city":"Bern"}}"#)?`:

| | |
|---|---|
| `j.str("name")` | `"Ada"`; `""` when missing; a number or bool as text; an object as JSON text |
| `j.int("age")` | `36` (`i64`); 0 when missing; also reads `"36"` |
| `j.num("age")` | `36.0` (`f64`) |
| `j.bool("ok")` | `false` when missing |
| `j.at("home").str("city")` | `"Bern"`; `at` on something missing is null, so chains are safe |
| `j.has("age")` | there, and not null |
| `j.need("age")?` | the value, or the failure `missing` with the key's name |
| `j.at("tags").items()` | `Vec<zlo.Json>`; empty when it is not a list |
| `j.at("tags").nth(0)` | item 0, or null |
| `j.keys()` | `Vec<str>` |
| `j.len()` | items of a list, keys of an object (`u64`) |
| `j.is_null()` | |
| `j.to_text()` | one line of JSON |

`str`, `int`, `num` and `bool` take a key. For the value itself: `as_str()`, `as_int()`, `as_num()`, `as_bool()`.

```blood
for tag in j.at("tags").items() { zlo.say(tag.as_str()) }
for key in j.keys() { zlo.say("$key = ${j.str(key)}") }
```

`"${j.at("home")}"` writes a text without quotes and anything else as JSON. `a == b` compares two values; the order of keys counts.

## Build

```blood
let o = zlo.obj().set("name", "Ada").set("age", 36i64).set("tags", names)
o.put("seen", true)          // in place
let l = zlo.list()
l.push(o)                    // in place; keeps a copy of o
l.push(zlo.obj().set("name", "Bo"))
```

- `set` and `add` are for chains and answer the new value: `zlo.list().add("a").add("b")`. `put` and `push` change it in place and answer nothing.
- Write `o = o.set(..)` or `o.put(..)`, never `o.set(..)` alone: that gives `o` away.
- A bare number needs its type: `36i64`, `1.5f64`. A variable or `xs.len()` has one already.
- `zlo.json(value)` turns any value into JSON, `zlo.null()` is null.
- A long literal is easier as text: `zlo.parse(r#"{"a": [1, 2]}"#)?`.

## Your own types

Only worth it for many fields. Types stand outside the body, so the script is a full file (see `language`):

```blood
@derive(std.Json)
struct Pr { number: i64, title: str, url: str = "" }

pub fn run() needs { zlo.Host } fails { zlo.Failed, std.json.Bad } {
    for item in zlo.sh_json("gh pr list --json number,title,url")?.items() {
        let pr: Pr = item.read<Pr>()?
        zlo.say("#${pr.number} ${pr.title}")
    }
}
```

`read` is strict: a field that is missing and has no default is a failure. Unknown fields are skipped.
