---
title: "Web GUI: Workspace files and Finder"
summary: Preview or download workspace files and set up Finder on macOS.
order: 172
---

# Web GUI: Workspace files and Finder

Browse registered workspaces from the browser. If Holon runs on the same Mac, you can also open files in Finder.

Back to [Use the Web GUI](./use-web-gui.md).

## Workspace File Browser

Open **Files** in the context side panel, or follow a file reference in a
conversation (including bare host file paths in agent replies, which link
automatically). Selecting a file opens its preview. Markdown supports **Preview**
and **Source** modes; text files support syntax highlighting.

- **Floating viewer** — pop out the file browser into a floating window so you can read or browse files while keeping the conversation visible.
- **Browse folder** switches back to the directory while retaining the selected
  file and reading position. Expanded panels can show directory and preview
  together.
- The location row contains the workspace selector and folder breadcrumb. Long
  paths collapse their ancestors into a menu. **File information** shows the full
  path, execution root, type, size, and modification time.
- **File actions** contains copy path, copy Markdown reference, copy web link,
  download, and refresh. **Open in new tab** provides a dedicated viewer. In the
  directory view, the actions menu also offers **Copy directory absolute path**.
- The panel's Back button returns through file navigation to its source. The
  top-right close button closes the side panel.

Files are resolved against registered workspaces and execution roots. Absolute
paths inside registered roots or an existing linked Git worktree of a registered
workspace resolve to a complete location; file references also accept `file://`
URLs for those paths. Path traversal and symlink escapes are blocked. Code
previews accept GitHub-style line fragments (`#L12`, `#L12-L34`), scroll to and
highlight the requested range, and still open the file normally when the range
is inaccurate or out of range. Text previews are capped at 1 MB;
downloads can retrieve the complete file.
Workspace files are read only when you open them. If a WorkItem plan file
changes on disk, the browser asks before reloading it.

### Optional Finder integration (macOS)

When Holon runs directly on the same Mac as your browser, explicitly enable
desktop integration at startup:

```bash
holon daemon start --access local --desktop-integration
# To enable it on an already running local instance, restart intentionally:
holon daemon restart --access local --desktop-integration
```

The Holon macOS menu app defaults to `--desktop-integration` for its managed
daemon and preserves the opt-in independently of LAN access. At a
localhost/loopback browser entry point, the file actions menu offers
**Show in Holon host's Finder**. It locates the selected
file without opening or executing its contents. Other platforms continue to
support preview, copying, and downloading.

Direct CLI launches default to off and require an explicit option. The menu app
retains the independent setting; a CLI restart retains it unless overridden
with `--desktop-integration=false`. LAN and Serve do not disable Finder.
Authorized remote API calls can reveal a validated path on the Holon host;
the Web UI hides this action at LAN/Serve origins only to prevent misclicks.
A loopback address does not prove that files belong to the computer displaying
the browser. The
connection indicator says **Loopback address**, rather than claiming that the
runtime is local.
