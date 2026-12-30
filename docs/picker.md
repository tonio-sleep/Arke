# Arke Picker & Windows Common Item Dialog Integration

Arke includes a fast, keyboard-first modal **Arke Picker** (Open File, Select Folder, and Save File) that shares Arke's theme, components, sidebar favorites/places/recents, breadcrumb bar, type-to-filter search, multi-select, and inline New Folder creation.

You can use it in three ways:
1. **CLI** (`arke --pick-file` / `arke --pick-folder`) from scripts, editors, and launchers.
2. **Integration API** (`{"v":1,"cmd":"pick",...}`) over `arke --api` or Arke's resident named pipe.
3. **Optional Windows 11 Common Item Dialog COM Shim** (`arke_dialog_shim.dll`), registered **per-user only in `HKCU`** to intercept `IFileOpenDialog` / `IFileSaveDialog` for desktop apps and browsers, with automatic transparent fallback to Windows' native `comdlg32.dll` on any error or unsupported feature.

---

## 1. CLI Usage

### Pick a folder
```powershell
arke.exe --pick-folder --start "C:\Projects" --title "Choose Project Folder"
arke.exe --pick-folder --multiple
```

### Pick one or more files
```powershell
arke.exe --pick-file --start "C:\Users\me\Videos" --multiple --filter "Videos|*.mkv;*.mp4" --filter "All files|*.*"
```

### Save a file
```powershell
arke.exe --pick-file --save --start "C:\Users\me\Documents" --default-name "report" --default-ext "pdf" --filter "PDF|*.pdf" --filter "All files|*.*"
```

### Output format & exit codes
Arke writes a single JSON line to stdout:

```json
{"ok":true,"cancelled":false,"fallback":false,"paths":["C:\\Projects\\Arke"],"folder":"C:\\Projects","filter_index":1}
```

- **Exit code `0`**: user confirmed a selection (`ok: true`, `paths` non-empty).
- **Exit code `1`**: user cancelled (`cancelled: true`) or an error occurred (`error: "..."`).

### Supported CLI flags
| Flag | Description |
| --- | --- |
| `--pick-file` | Open file picker (combine with `--save` for Save As mode) |
| `--pick-folder` | Open folder picker |
| `--start <path>` | Force initial directory (overrides remembered last folder) |
| `--default-dir <path>` | Fallback directory when no remembered folder exists |
| `--title <text>` | Custom dialog window title |
| `--ok-label <text>` | Custom primary confirm button label |
| `--cancel-label <text>` | Custom cancel button label |
| `--multiple` | Allow selecting multiple files or folders |
| `--filter "Name\|*.ext;*.ext"` | Add a file type filter (repeatable) |
| `--filter-index <n>` | 1-based initial active filter |
| `--save` | Save As mode (filename input, auto-extension, overwrite confirmation) |
| `--default-name <name>` | Pre-filled filename for Save mode |
| `--default-ext <ext>` | Fallback extension appended in Save mode when filename has none |
| `--no-overwrite-prompt` | Skip overwrite confirmation banner in Save mode |
| `--show-hidden` | Force displaying hidden files |
| `--client-id <id>` | Key used to remember the last visited folder across runs |
| `--owner <hwnd>` | Optional numeric Win32 HWND (decimal or `0x...`) to parent the modal window |

---

## 2. Keyboard-First Picker Controls

| Key | Action |
| --- | --- |
| `Up` / `Down` / `Home` / `End` / `PgUp` / `PgDn` | Move cursor through the file list |
| `Shift+Up` / `Shift+Down` / `Ctrl+A` | Multi-select (when `--multiple` / `FOS_ALLOWMULTISELECT` is enabled) |
| Type any letters while list is focused | Instant live type-to-filter search (substring + subsequence match) |
| `Ctrl+F` | Focus filter box |
| `Ctrl+L` / `Alt+D` | Edit path bar directly (`Enter` navigates, `Esc` restores breadcrumbs) |
| `Enter` | Open highlighted folder (file mode) or confirm selection |
| `Right` | Enter highlighted folder (works in folder-pick mode too) |
| `Ctrl+Enter` | Confirm immediately |
| `Backspace` / `Alt+Up` | Go to parent folder |
| `Alt+Left` / `Alt+Right` | Back / Forward history |
| `Ctrl+Shift+N` | Create a new folder inline and enter it |
| `F5` | Refresh current folder |
| `Esc` | Dismiss filter/popup/inline prompt first, then cancel dialog |

---

## 3. Integration API (`cmd: "pick"`)

External scripts and tools can invoke Arke Picker over `arke.exe --api`:

```powershell
echo {"v":1,"cmd":"pick","mode":"open_file","multiple":true,"filters":["Images|*.png;*.jpg"]} | arke.exe --api -
```

Notes:
- Because `pick` is interactive and waits for user input, it runs over `arke.exe --api` / Arke's resident named pipe (concurrent worker thread so normal Arke launches and `state` queries never block).
- Sending `cmd: "pick"` over `WM_COPYDATA` returns `unavailable` so it never blocks a window procedure on the UI thread.

---

## 4. Windows 11 Common Item Dialog Replacement (Per-User HKCU COM Shim)

Windows has **no built-in setting** to replace the system Open/Save/Select-Folder dialogs (`IFileOpenDialog` / `IFileSaveDialog`). Arke provides an **opt-in, per-user (`HKCU`-only), fully reversible COM shim DLL** (`arke_dialog_shim.dll`) that registers for:

- `CLSID_FileOpenDialog`: `{DC1C5A9C-E88A-4dde-A5A1-60F82A20AEF7}`
- `CLSID_FileSaveDialog`: `{C0B4E2F3-BA21-4773-8DBA-335EC946EB8B}`

### Architecture
```text
Host app (Chrome, Edge, VS Code, Electron, Win32 app)
  └─ CoCreateInstance(CLSID_FileOpenDialog / CLSID_FileSaveDialog)
       └─ HKCU\Software\Classes\CLSID\{...}\InProcServer32 -> arke_dialog_shim.dll
            ├─ Checks kill switches / exclusions / Shift key / circuit breaker
            ├─ Records SetOptions, SetTitle, SetFileTypes, SetFileTypeIndex,
            │  SetDefaultExtension, SetFileName, SetFolder, SetDefaultFolder,
            │  SetClientGuid, AddPlace, SetSaveAsItem, Advise(IFileDialogEvents)
            ├─ On Show(hwndOwner):
            │    ├─ Spawns `arke.exe --picker-host` (which fast-paths to resident Arke pipe)
            │    ├─ Pumps owner window messages (MsgWaitForMultipleObjects) + RAII OwnerGuard
            │    ├─ Builds genuine Windows IShellItem (with IFileSystemBindData for Save As)
            │    │  and IShellItemArray (SHCreateShellItemArrayFromIDLists)
            │    └─ Returns S_OK on confirm or HRESULT_FROM_WIN32(ERROR_CANCELLED) on cancel
            └─ On ANY error, kill switch, missing arke.exe, non-filesystem folder, or
               IFileDialogCustomize usage:
                 └─ Loads %SystemRoot%\System32\comdlg32.dll (LOAD_LIBRARY_SEARCH_SYSTEM32),
                    replays every recorded property, and runs the genuine native Windows dialog.
```

### Build & Enable
On Windows (x64):
```powershell
cargo build --release -p arke-app -p arke-dialog-shim
# Ensure arke_dialog_shim.dll sits beside arke.exe (e.g. target\release\)
.\target\release\arke.exe --dialog-enable
.\target\release\arke.exe --dialog-status
```

### Disable / Status (One-Command Recovery)
```powershell
arke.exe --dialog-disable
arke.exe --dialog-status --json
```

`arke.exe --restore-explorer` and `arke.exe --uninstall` also automatically unregister the HKCU dialog shim.

---

## 5. Risk, Limitations & Recovery Guide

### What changes on your system
- **Only** two per-user registry keys under `HKCU\Software\Classes\CLSID\`:
  - `HKCU\Software\Classes\CLSID\{DC1C5A9C-E88A-4dde-A5A1-60F82A20AEF7}`
  - `HKCU\Software\Classes\CLSID\{C0B4E2F3-BA21-4773-8DBA-335EC946EB8B}`
- **Config & logs** under `%LOCALAPPDATA%\Arke\`:
  - `dialog-shim.json` (enabled flag + `arke.exe` path)
  - `dialog-shim.log` (rotating diagnostic log, capped at 2 MiB)
  - `picker-last-dirs.json` (remembered last folders per app / client GUID)
- **Never modifies `HKLM`, `System32`, `comdlg32.dll`, or any system file**, and uses **no DLL injection**.

### Emergency Kill Switches (Instant Bypass — No Restart Required)
If any app misbehaves, you have **five** independent escape hatches:
1. **One-command disable:** `arke.exe --dialog-disable` (deletes both HKCU CLSID keys immediately).
2. **Hold `Shift`** while triggering Open/Save in any app: opens the native Windows dialog for that single call.
3. **File kill switch:** create an empty file `%LOCALAPPDATA%\Arke\dialog-shim.disabled` — every loaded shim immediately bypasses Arke without restarting apps or touching the registry.
4. **Environment variable:** set `ARKE_NATIVE_DIALOG=1` (per-process or system-wide).
5. **Per-app exclusion list:** create `%LOCALAPPDATA%\Arke\dialog-shim-exclude.txt` and add one executable name per line (e.g. `Photoshop.exe`). System hosts (`explorer.exe`, `arke.exe`, `consent.exe`, `msiexec.exe`, `regedit.exe`, `mmc.exe`, etc.) are always excluded by default.
6. **Automatic circuit breaker:** if IPC fails 3 consecutive times in a process, the shim automatically falls back to native dialogs for the rest of that process.

### Manual Registry Recovery (even if `arke.exe` was deleted)
```powershell
reg delete "HKCU\Software\Classes\CLSID\{DC1C5A9C-E88A-4dde-A5A1-60F82A20AEF7}" /f
reg delete "HKCU\Software\Classes\CLSID\{C0B4E2F3-BA21-4773-8DBA-335EC946EB8B}" /f
```

### Known Limitations
- **Apps using `IFileDialogCustomize`** (for example Windows Notepad's Encoding combobox or apps adding custom checkboxes): the shim transparently falls back to the native Windows dialog so custom controls are never lost or broken.
- **Virtual non-filesystem folders** (e.g., Control Panel, Shell libraries passed to `SetFolder`): transparently falls back to native.
- **Sandboxed / UWP / AppContainer apps & elevated (Administrator) apps**: may not read per-user `HKCU` COM registrations or may block spawning `arke.exe`; they automatically use the native Windows dialog.
- **32-bit (WOW64) apps on 64-bit Windows**: read `WOW6432Node` and continue using the native Windows dialog unless a 32-bit shim DLL is built and registered separately.
- **Legacy Win32 dialogs (`GetOpenFileNameW` / `SHBrowseForFolderW`)**: do not use Common Item Dialog COM CLSIDs and continue using Windows' native dialog.

---

## 6. Optional Companion: AutoHotkey v2 Dialog Bridge

If you prefer **not** to register any COM shim at all, you can still speed up native Windows Open/Save dialogs with the optional AutoHotkey v2 helper at [`tools/dialog-bridge/arke-dialog-bridge.ahk`](../tools/dialog-bridge/arke-dialog-bridge.ahk).

- Keep Arke open in the folder you want.
- When any standard Windows Open/Save dialog is active, press **`Ctrl+G`**.
- The script queries `arke.exe --api {"v":1,"cmd":"state","selection":false}` and jumps the native dialog directly to Arke's active folder.

---

## 7. Manual Test Plan (Windows 11)

Run through this checklist after building `arke.exe` and `arke_dialog_shim.dll`:

1. **CLI smoke tests (without COM shim enabled):**
   - `arke.exe --pick-folder --start C:\Windows` -> select a folder -> verify JSON stdout with `ok: true`, exact path, exit code `0`.
   - `arke.exe --pick-file --multiple --filter "Text|*.txt" --filter "All|*.*"` -> Ctrl+Click two `.txt` files -> verify `paths` has 2 entries and `filter_index: 1`.
   - Press `Esc` or click `Cancel` -> verify `cancelled: true`, exit code `1`.
   - `arke.exe --pick-file --save --default-name demo --default-ext md --filter "Markdown|*.md"` -> confirm -> verify `demo.md` returned; repeat on an existing file -> verify inline overwrite confirmation bar appears.
   - Verify New Folder (`Ctrl+Shift+N`) creates a folder and navigates into it.
2. **Integration API test:**
   - Start Arke resident; run `echo {"v":1,"cmd":"pick","mode":"open_folder"} | arke.exe --api -`.
   - While picker is open, press `Win+E` or run `arke.exe --api "{\"v\":1,\"cmd\":\"state\"}"` in another terminal -> verify resident Arke remains responsive and does not block.
3. **Enable HKCU COM shim:**
   - Run `arke.exe --dialog-enable` and verify `arke.exe --dialog-status` shows `ENABLED`, both CLSIDs registered, DLL exists.
4. **Real host apps:**
   - **Chrome / Edge**: open `Ctrl+O` (single file), upload `<input type="file" multiple>` (multi-select), `Ctrl+S` (Save As with non-existent filename + filter index), and folder upload (`webkitdirectory` -> `FOS_PICKFOLDERS`).
   - **VS Code**: `File -> Open Folder` (`FOS_PICKFOLDERS`), `File -> Open File` (`Ctrl+O`), `File -> Save As`.
   - **Notepad**: `File -> Save As` (uses `IFileDialogCustomize` for Encoding dropdown) -> verify transparent fallback to native Windows dialog with Encoding dropdown intact and `fallback ... customize-*` entry in `%LOCALAPPDATA%\Arke\dialog-shim.log`.
   - **Arke Settings -> Browse**: verify no recursion (native dialog opens cleanly because `arke.exe` is excluded and sets `ARKE_NATIVE_DIALOG=1`).
5. **Kill switches & crash safety:**
   - Hold **Shift** while pressing `Ctrl+O` in Chrome -> native dialog appears; `dialog-shim.log` records `shift-bypass`.
   - Create `%LOCALAPPDATA%\Arke\dialog-shim.disabled` -> open dialog in Chrome without restarting Chrome -> native dialog appears; delete the file -> Arke Picker works again.
   - Temporarily rename `arke.exe` -> open dialog in Chrome -> native dialog appears cleanly without hanging or crashing Chrome; restore `arke.exe`.
6. **One-command disable & clean recovery:**
   - Run `arke.exe --dialog-disable`.
   - Run `arke.exe --dialog-status` -> verify `DISABLED (native Windows dialogs)`.
   - Verify `reg query HKCU\Software\Classes\CLSID\{DC1C5A9C-E88A-4dde-A5A1-60F82A20AEF7}` returns key not found.
   - Verify normal `arke.exe` folder open and `Win+E` have zero regressions.
