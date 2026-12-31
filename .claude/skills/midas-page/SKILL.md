---
name: midas-page
description: How to change Midas's page (ui/index.html), what it reads from the server, and the Mac app around it, and how to look at the result in a real browser at every size and theme. Use when planning, building, testing or reviewing anything the user sees, also a wording, a colour or a single button.
---

# The page

One file, `ui/index.html`, without a framework or a build step. The rules on its design are in `CLAUDE.md`, "The page was redesigned". This is what goes wrong in practice.

## Building
- **Text is never HTML.** Use `el(tag, attributes, ...children)`. `html()` is only for drawings in the file itself.
- **Reuse** `btn`, `popup`, `sure`, `toast`, `pill`, `ic`, `list`, `say`, `post`, `get`, `draw` before you write another one.
- **`draw(id, data, fn)` redraws only when `data` changes.** Everything `fn` shows has to be in `data`, or it stays old. Fields that hold typed text and `details` need an `id`, or a refresh loses them.
- The page asks for `/state` every two seconds. It has to work when a new field is missing, and when `S` is still null.
- An action goes through `post(..)` and shows the refusal it gets back. A button that cannot work is not offered; the server refuses it all the same.
- **Long words**: titles, branch names, paths and answers come from users. Give what holds them `overflow-wrap:anywhere`, and `min-width:0` inside a flex or grid box. This is the most frequent fault the testers find.
- Colours by their role, from the variables. Look at *High contrast* too, where neighbouring greys come close to each other.
- Every control works by keyboard and has a name (`aria-label` if it has no text). Movement asks `still()`.
- Change lines where they are. Do not reformat or move others: many tasks change this file at the same time.
- WebKit runs the same page in the Mac app: no feature that only Chrome has. Links between page and menu are in `desktop/src/menu.rs`.

## Looking at it
A Midas of your own, on a made-up project, with the scripted Claude, so that nothing costs money. Run these in the repository's top folder. In a Midas task the test step has one already (its address is in your instructions); use that, and start no second one.

```bash
sh .claude/skills/midas-page/scripts/sandbox.sh
```

It stays in the foreground, so run it in the background. It prints its folder; the page's address, with the key after `#`, is in `midas.url` there. Then measure every page at five sizes and in three looks, with screenshots:

```bash
node .claude/skills/midas-page/scripts/look.mjs "<address>" <folder for pictures>
```

It reports errors in the script and everything that is wider than the window, also after it has put a 100-letter word into every title. Ends with 1 if it found something. It opens the main pages only: go yourself to the window, card or task page you changed, with `backend/browser.mjs`, and look at one or two pictures.

- `MIDAS_CHROME` names the browser if it is not the usual one.
- Never use port 8800 or `~/Library/Application Support/Midas`: that is the user's own Midas.
- End what you started, by its own process, and remove its folder.
- Safari's engine is not covered. Say so in your result.
