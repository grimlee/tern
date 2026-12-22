# JSON Explorer

`jsonx` opens JSON files in a "JSON Explorer" block: a collapsible tree
with members in document order, a breadcrumb, and the jq path of the
selected value one key away. Its window half routes plain `.json` opens to
the explorer, behind a switch the user controls. It is the example for a
file-backed block and for `tern.route.open`.

## What it demonstrates

| Surface | Half | Used for |
| --- | --- | --- |
| `[[blocks]]` with `files` and `palette = false` | Manifest | "Open with › JSON Explorer" for `*.json` and `*.geojson` |
| `tern.block.define` with `init`, `title`, `view`, `key`, `event`, `save` | Host | The explorer |
| Launch `args`, `BlockCx.cwd` | Host | The file to show |
| `tern.process.run` (`wc -c`), `tern.fs.read` | Host | Measuring, then reading the file |
| `ui.list` with `selected`, `max` and keyed items | Host | The tree, its cursor and clicks |
| `ui.diagnostic`, `ui.card`, badge `actions` | Host | Error views with Open as text and Reload |
| `BlockCx:copy`, `BlockCx:toast`, `BlockCx:open` | Host | Copying jq paths, opening the file as text |
| `save` and `init`'s `saved` | Host | The expanded containers and the cursor |
| `tern.route.open` | Window | Sending `.json` opens to the explorer |
| `tern.command`, `tern.kv` | Window | The switch, and remembering it |

## Install

```sh
tern plugin install github.com/stencil-hq/tern/sdk/plugins/examples/jsonx
```

While you change it, clone the SDK and link the folder instead, so Tern
reloads it on every save:

```sh
git clone --depth 1 --filter=blob:none --sparse https://github.com/stencil-hq/tern
git -C tern sparse-checkout set sdk
tern plugin link tern/sdk/plugins/examples/jsonx
```

Open a `.json` file from the Files pane or the palette, or choose
**Open With › JSON Explorer** in any JSON file's menu.

## Design

### How a file reaches the block

The block needs a path, and there are three ways in:

| Way in | How the path arrives |
| --- | --- |
| "Open With › JSON Explorer" in a file menu | Tern matches the file name against the block's `files` globs and starts the block with the absolute path as `args[1]`, its `cwd` the file's folder |
| The window's route | `{block = "jsonx.explorer", args = {req.path}}` |
| Another plugin | `cx:new_block("jsonx.explorer", { path })` |

`palette = false` keeps "New JSON Explorer block" out of the palette: a
block started without a file can only say so. `init` resolves a relative
path against `cx.cwd`, because `tern.fs` resolves relative paths against
the plugin's own folder.

### Measuring before reading

`tern.fs.read` reads the whole file into memory first, in the daemon's
process, and only then hands it to Luau. A 2 GB log someone named
`.json` would be read in full before any check could run. So the block
asks `wc -c` for the size first, through `tern.process.run`, which does not
block the worker. For a regular file, `wc -c` takes the size from the
file's metadata rather than reading it. Only a file at or below 4 MiB is
then read and parsed.
When `wc` fails (no such file, a directory, permissions), the block reads
anyway so the error view shows `tern.fs.read`'s own message; when no
process can be started at all (`tern.process.run` raises, as it does on
iOS), it reads directly and checks the length afterwards.

The limit comes from the host's call budget. Parsing happens in the
process callback, which is one call into the plugin with a 2-second
budget; a call that runs longer fails, and Tern pauses that hook for a
while. A 4 MiB file parses within the budget on an Apple M4
Max. Slower machines have less headroom, and a larger limit would turn a
big file into a budget error instead of an error view.

### Why it parses JSON itself

`tern.json.decode` is the natural first choice and the wrong one for a
viewer:

| `tern.json.decode` | What a viewer needs |
| --- | --- |
| Objects become Lua tables, which have no member order | Members in the order the file lists them |
| `null` object members are dropped | Every member, `null` included |
| Numbers become Lua numbers (`1.50` → `1.5`, big integers lose digits) | Numbers exactly as written |
| Duplicate member names: one survives, silently | A count of them |

So `host.luau` has a small strict JSON parser. It scans with
`string.find` instead of character by character, keeps each object's
member names in an array beside its values, keeps number literals as
text, decodes string escapes (surrogate pairs included), skips a UTF-8
byte order mark, and rejects nesting deeper than 512 levels so the
recursive descent cannot exhaust the stack. A duplicate member name
replaces the earlier value in place, as jq does, and the dock reports how
many there were. The file must be valid UTF-8 (`tern.fs.read` returns raw
bytes, and view text must be UTF-8), which `utf8.len` checks before
parsing.

A parse error is raised as a `{msg, pos}` table and caught with `pcall`.
The block turns the byte offset into a line and column and shows it with
`ui.diagnostic`, whose location links to the file. Minified JSON is one
long line, so the snippet is cut to the 120 characters around the error.

### Rows and their keys

The tree is a flat `ui.list`. After every change `relayout` walks the
parsed value and emits one row per visible node: the root, and the
children of every expanded container. Each row's key is its jq path
(`.`, `.features`, `.features[3]`, `.features[3].properties["name:en"]`),
which is unique and also exactly what `y` copies. Node ids are built from
keys, so a row's id is `main.tree.<jq path>` however the rows above it
change; the list's `selected` prop and its `select`/`activate` events use
those ids.

Indentation is two spaces per level at the start of the label, which list
rows keep because they don't collapse white space. Containers show `▸` or
`▾` and their size in the right-aligned value; scalars show their value,
colored by type, strings cut to 200 characters.

Two limits keep the view small enough to rebuild on every key press:

| Limit | Effect |
| --- | --- |
| 1000 children per container | A "… N more" row; `Enter` on it shows 1000 more |
| 20 000 rows in total | Rows stop there and the dock asks you to collapse something |

As in the [Review Queue](review-queue.md), the list sits inside
`ui.col({ … })`, because a region draws the children of the node `view`
returns rather than that node, and it has a `max = { lines = … }` height
derived from `cx.rows`, so it scrolls itself and keeps the cursor in view.
The block has no `resize` handler: Tern runs `view` again when the pane
changes size, and the height follows `cx.rows`.

### Keys

| Key | Action |
| --- | --- |
| `↑`/`↓`, `k`/`j` | Move |
| `PageUp`/`PageDown`, `Home`/`End`, `g`/`G` | Jump |
| `→`, `l` | Expand a container, or step onto its first child |
| `←`, `h` | Collapse a container, or step out to the parent |
| `Enter`, `Space`, double click | Toggle; on "… N more", show more |
| `y` | Copy the jq path |
| `c` | Collapse everything |
| `r` | Read the file again, keeping what is expanded |
| `o` | Open the file as text |

The dock shows the breadcrumb (the labels from the root to the cursor),
the jq path with the value's type and size, any notices, and the keys.

### Saved state

`save` returns the expanded paths and the cursor:

```lua
return { expanded = tern.json.array(open), cursor = state.cursor }
```

Tern runs `save` after every handler and stores the result only when its
JSON differs from the last one. Lua tables iterate in no particular order,
so the paths are sorted first; otherwise an unchanged set could encode
differently and be stored again. `tern.json.array` keeps an empty set an
array. After a restart `init` gets the table back as `saved`; paths that no
longer exist in the file are harmless, and a cursor that no longer exists
falls back to the root.

### Opening as text without looping

"Open as text" calls `cx:open(path)` on the block's cx. A block's open is
treated like a link: it goes through `tern.route.link`, then opens the
file with origin `link`. The route below ignores `link` opens, so the
editor opens instead of a second explorer.

### The route and its switch

```lua
tern.route.open(function(req: OpenRequest, _cx: WindowCx): RouteDecision?
```

The route claims an open only when all of these hold:

| Condition | Why |
| --- | --- |
| The switch is on | The user turned the takeover off |
| `req.how == "default"` | Beside, below, split, tab, replace and preview are explicit placements for the editor |
| `req.line == nil` | `file.json:12` from the palette asks for a line, which the explorer has no use for |
| `req.origin` is `files` or `palette` | Links in panes, drops, `tern open` and the system keep their usual behavior |
| The path ends in `.json` (any case) | `.geojson` stays opt-in through "Open with" |

The decision is `{block = "jsonx.explorer", args = {req.path}}`.

The switch is the command "Toggle JSON explorer for .json opens", stored
under `route_json` in `tern.kv`. Absent means on. The route reads it on
every open: `tern.kv` is one store shared by every window (a VM re-reads
`kv.json` only when the file changed), so flipping the switch in one window
applies in every other at once.

## Limits

- Routed opens start the block on the file's host, so a `.json` file on a
  remote host is read there, by that host's copy of the plugin.
- If the file's host doesn't have the plugin, a routed open shows nothing
  but an error toast ("Could not open the block"); install the plugin there,
  or turn the switch off.
- Files over 4 MiB are refused rather than streamed.
- Duplicate member names keep the last value; the earlier ones are not
  shown.

## Code

`plugin.toml`:

```toml
{{#include ../../../sdk/plugins/examples/jsonx/plugin.toml}}
```

`host.luau`:

```lua
{{#include ../../../sdk/plugins/examples/jsonx/host.luau}}
```

`window.luau`:

```lua
{{#include ../../../sdk/plugins/examples/jsonx/window.luau}}
```
