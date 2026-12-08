# Kinetic PDF privacy policy

Effective 8 October 2026. Kinetic PDF is published by Corymbia Software.

## The short version

Corymbia Software does not collect your PDFs or personal information through
Kinetic PDF. There are no accounts, analytics, advertising or tracking. Files
stay in the locations you choose during ordinary use. If you enable assistant access, your
chosen assistant can read content and may send it to its AI provider.

## Your files

Kinetic PDF opens and saves the PDF files you choose, including on accessible
network or mapped drives. It does not upload them to Corymbia Software. Highlights, notes and markups are written into the PDF
file itself when you save. An assistant you connect can also read and edit
these files through the commands you authorize. If you share a PDF, whoever
you share it with
can see them.

The name you enter under "Your name on new notes" is saved into each note you
add, as PDFs normally record, so anyone you share the file with can see it.

## What stays on your PC

To work quickly, Kinetic PDF keeps a few files in your Windows user folders:

- a cache of pages that were slow to draw, in `%LOCALAPPDATA%\kinetic-pdf`
  (limited to 1 GB, and removed by deleting that folder);
- the PDF rendering library it uses, in the same folder;
- the name you enter for new notes, in `%APPDATA%\kinetic-pdf\author.txt`;
- your scroll and zoom speeds, and which version of the app last ran (so it
  can show what changed after an update), in
  `%APPDATA%\kinetic-pdf\settings.json`;
- named tools and their settings in
  `%LOCALAPPDATA%\kinetic-pdf\tools.json`.

Kinetic PDF does not upload these local settings or cache files. Assistant
access can expose document information and tool settings to a connected client.

## Network use

For updates, the Microsoft Store version uses Windows rather than connecting
to a Corymbia Software server. It
asks Windows whether the Microsoft Store has a newer version of the app, a few
seconds after it starts and every 12 hours while it stays open, and the Store
installs one only if you choose to. Windows and the Microsoft Store handle that
request, and Microsoft's privacy statement applies to it. Kinetic PDF sends
no document content through the update check.

The version downloaded from GitHub checks
[github.com/c0deZ3R0/kinetic-pdf](https://github.com/c0deZ3R0/kinetic-pdf)
for a newer release a few seconds after it starts and every 12 hours while it
stays open, and downloads the update
only if you choose to install it. That request includes the app's version
number. As with any website visit, GitHub can see your IP address; its own
privacy statement applies to that. No other information is sent.

## Assistant findings

The optional local findings cache stores short observations, their evidence source, and optional page coordinates as plaintext under `%LOCALAPPDATA%\kinetic-pdf\assistant-findings`. It is separate from the page image cache. Enabling assistant access does not itself enable findings. Disable the findings checkbox to stop access; close Kinetic and delete the folder to clear it. In contrast, portable findings are visible page pins, written only when you ask the assistant for one, and become part of the shared PDF when you save it. Neither feature embeds the assistant conversation, model vectors, or page screenshots.

## Optional assistant access (MCP)

Assistant access is off by default. In **Settings → Assistant access**, choosing **Enable MCP** and confirming the notice grants standing permission: while Kinetic runs, anyone with the credential can reach any open document in an unpaused window, now and after restarts. Empty windows are shared too. Click **Assistant on** to open Settings. **Pause this window** excludes only this window until resumed or closed. **Turn off for every window** withdraws all windows and restores the default without changing the credential.

Enabled windows share one authenticated loopback listener on your PC
(`127.0.0.1`). Clients can list and control only enabled windows. This limits
routing, not which files or user-wide data those windows may access: recent paths,
preferences and the clipboard can be shared, including across windows.
With the user's connection credential a client can read PDF text, page
images, the page's drawn shapes, annotations, document paths, layer names, tool
settings, preferences and recent file paths, and application state, and can
control navigation, tools, document edits and saving. Kinetic PDF
sends that information to the connected local client, not directly to an AI
provider. The client may send it to its provider; that client/provider's
privacy policy and settings govern its use. Only connect a client you trust.

The random connection credential persists in this Windows user's Credential Manager
on this PC, not a settings file. Kinetic does not log it. Copying the token puts it
on the clipboard; clipboard history, process memory and client config may retain
copies. The setup snippets reference an environment variable rather than expanding
the token into command-line arguments. Full-trust
software running as you may read your credentials. Disable or close a window to stop
its queued calls. Already-started operations may finish; other enabled windows remain
reachable. Disable the last window and the listener closes. Rotate or revoke in
Settings to invalidate the credential for every window and client. Rotation keeps the selected permission; revocation also clears standing permission. A successful
change also stops unstarted effects of assistant demos and pending placements.
It does not erase copies held by other software. If Settings reports failure,
do not assume revocation succeeded: close all Kinetic windows, resolve the error and retry before reconnecting clients.

The endpoint uses plain HTTP on loopback. While Kinetic is closed, another local
program, even under another account, could hold the port and capture the bearer from
a reconnecting client. Stop reconnecting clients on an unexpected port conflict;
rotate if in doubt and do not send the new token until Kinetic owns the port again.
A credential alone cannot enable any window.

A connected client can add, change and remove
markups, measurements, pins and layers, rearrange pages, and erase, cut or clip
parts of a page's own drawing (an erase is written into the page when the file
is saved). It can also change your unit and author preferences and saved tool
presets, and copy markups to the clipboard. Document changes stay unsaved until
the file is saved. Demo playback uses the same local application commands and
does not record or upload video; a recorder you choose governs any recording.

## Children

Kinetic PDF does not knowingly collect information from anyone, including
children.

## Changes

If this policy changes, the new version will be posted at this address with a
new effective date.

## Contact

Questions about this policy: open an issue at
[github.com/c0deZ3R0/kinetic-pdf/issues](https://github.com/c0deZ3R0/kinetic-pdf/issues).
