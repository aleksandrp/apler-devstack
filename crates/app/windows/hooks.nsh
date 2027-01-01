; Windows cannot overwrite a running program but can rename it. apler-ds.exe may still run
; in a terminal or serve as php, composer, or wp. The app deletes the renamed files later.
!macro NSIS_HOOK_PREINSTALL
  ; The user may decline to close the app. Ask before the first change.
  !insertmacro CheckIfAppIsRunning "$INSTDIR\${MAINBINARYNAME}.exe" "${PRODUCTNAME}"
  Delete "$INSTDIR\*.old"
  IfFileExists "$INSTDIR\apler-ds.exe" 0 apler_ds_ready
    GetTempFileName $R0 "$INSTDIR"
    Delete "$R0"
    Rename "$INSTDIR\apler-ds.exe" "$R0.old"
  apler_ds_ready:
  ClearErrors
!macroend

!macro NSIS_HOOK_PREUNINSTALL
  Delete "$INSTDIR\*.old"
!macroend
