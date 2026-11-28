# Summer Code Technical Roadmap

This document outlines planned upcoming features and technical enhancements to expand **Summer** as a state-of-the-art terminal AI coding assistant. Items already built have moved to [`PROGRESS.md`](PROGRESS.md).

## 1. Structural Rewrite

* **Pattern-Based Rewrite:** Rewrite the matches of the `pattern` tool's structural search in place, with capture references (`($X == null)` → `($X.is_none())`), the way structural search-and-replace works in an IDE. Until then, each structural find has to be turned into an `edit` call by hand.

## 2. Multi-Model Parallel Comparison

* **Parallel Turn Dispatch:** Send a prompt simultaneously to two configured model providers. The provider side is ready: Anthropic, OpenAI, Gemini, Z.ai and Copilot are all reachable behind one `Provider` trait, and `bench --replay --against` already compares two recorded runs after the fact. What is missing is running both live in one session.
* **Side-by-Side TUI View:** Render streaming completions side-by-side in split panes to evaluate code quality, reasoning depth, and latency in real time.

## 3. Modal Editing

* **Custom Modal Keymaps:** The built-in hybrid Emacs/Vim keymap is done — `/keymap emacs|vim` switching, Vim normal/insert modal motions, and the visual status banner (Phase 11). What does not exist yet is *data-driven* modal state: a `~/.summer/keymap.json` that defines its own modes and per-mode bindings rather than selecting between the two built-ins. Until it does, a user who wants `jk` for insert→normal plus a custom normal mode has nowhere to write it down.

## 4. Speculative Dry-Run Sandboxing

* **Copy-on-Write Overlay:** Execute candidate shell commands in an isolated temporary copy-on-write overlay before committing filesystem changes to the workspace. Snapshots now make a *post-hoc* undo possible (`/rewind`); an overlay would make the dangerous command never touch the tree at all.

## 5. Closing the Web-Fetch Gap

* **Broker-Owned Transport:** The broker already resolves each host the web tools reach. What is still the client's rather than the broker's is the connect itself: `reqwest` opens a socket to an address the broker resolved, instead of being handed the `AuthorizedSocket` the broker already knows how to produce. That residue costs one unchecked TCP connect to a checked address, and closing it means owning the TLS handshake and the HTTP framing over a broker socket, which is a client library's job. The tractable version is a custom connector over `hyper`, not a hand-written client.

## 6. Session Branching

* **Fork From a Rewind:** `/rewind` restores the workspace but leaves the conversation intact. The journal already supports walking from any record id, so forking a genuine second branch from a rewind point (and switching between branches) is the natural next step.
