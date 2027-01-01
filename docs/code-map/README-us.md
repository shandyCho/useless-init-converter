# Code map

[한국어](README.md)

What each function and type of the Rust sources does, and a script that makes tables of them: what a function calls, who calls it, and which types hold which. The code structure document (Korean) is made from these tables. Tests are left out.

```sh
docs/code-map/render.py --check      # compare the descriptions with the sources
docs/code-map/render.py OUTDIR       # write one Markdown file per tab
```

It needs Python 3.11 or later and nothing else, and doesn't build anything.

| File | Contents |
| --- | --- |
| `items/TAB.txt` | The descriptions, in Korean, one file per tab |
| `manual-calls.txt` | Calls the script can't find, added by hand |
| `render.py` | Makes the tables; the tabs and their leads are at its top |
| `source.py` | Reads functions and types from the sources |
| `calls.py` | Works out which function calls which |

## When the sources have changed

1. Run `render.py --check`. It lists what is `new` (no description) and what is `gone` (only the description is left), and ends with 1 if there is any.
2. Add and remove those lines in `items/`.
3. Look through the changed functions too: `--check` sees names only, not whether a description is still right. `git diff OLD_TAG -- crates standalone` shows them.
4. Run `render.py OUTDIR` and replace the tabs of the document with the new files.

The tables follow the order of the files in `items/TAB.txt`. Its lines are:

```text
[crates/uinitconverter-base/src/state.rs] what the file is for
struct UnitState what the type is
fn UnitState::get what the function does
fn outer/inner a function inside another
```

## Limits

The script follows types only as far as this code needs. Calls into std and other crates are left out, and a call it can't resolve is missing from the tables. When you find one, add it to `manual-calls.txt`. Running another program and D-Bus calls aren't function calls and aren't in the tables.
