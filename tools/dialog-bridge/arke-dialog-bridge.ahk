; Arke Dialog Bridge (AutoHotkey v2)
; Jumps the currently active standard Windows Open/Save dialog (#32770)
; to the active folder in your running Arke window when you press Ctrl+G.
;
; Requirements: AutoHotkey v2.0+, arke.exe on PATH (or set ARKE_EXE below).
; This is an optional workflow bridge and does NOT modify Windows or replace dialogs.

#Requires AutoHotkey v2.0
#SingleInstance Force

ARKE_EXE := "arke.exe"

#HotIf WinActive("ahk_class #32770")
^g:: {
    folder := GetArkeActiveFolder()
    if (folder = "") {
        ToolTip("Arke: no active folder found")
        SetTimer(() => ToolTip(), -1500)
        return
    }
    JumpDialogToFolder(folder)
}
#HotIf

GetArkeActiveFolder() {
    global ARKE_EXE
    tmp := A_Temp "\arke-state-" A_TickCount ".json"
    cmd := Format('"{1}" --api "{{\"v\":1,\"cmd\":\"state\",\"selection\":false}}" > "{2}"', ARKE_EXE, tmp)
    RunWait(A_ComSpec " /c " cmd, , "Hide")
    if !FileExist(tmp)
        return ""
    json := FileRead(tmp, "UTF-8")
    try FileDelete(tmp)
    ; Extract the first active pane path from Arke's state JSON.
    if RegExMatch(json, '"path"\s*:\s*"((?:[^"\\]|\\.)*)"', &m) {
        path := StrReplace(m[1], "\\", "\")
        path := StrReplace(path, '\"', '"')
        return path
    }
    return ""
}

JumpDialogToFolder(folder) {
    hwnd := WinExist("A")
    if !hwnd
        return
    ; Focus the standard dialog's File Name edit box (Edit1), enter the folder path, and press Enter.
    try {
        saved := ControlGetText("Edit1", hwnd)
        ControlFocus("Edit1", hwnd)
        ControlSetText(folder, "Edit1", hwnd)
        ControlSend("{Enter}", "Edit1", hwnd)
        Sleep(120)
        ; Restore previous filename if the user was saving a file.
        if (saved != "" && !InStr(saved, "\")) {
            ControlSetText(saved, "Edit1", hwnd)
        }
    } catch {
        ; Fallback: use the address bar (Alt+D).
        Send("!d")
        Sleep(60)
        A_Clipboard := folder
        Send("^v{Enter}")
    }
}
