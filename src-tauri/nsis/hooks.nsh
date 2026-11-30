; Tauri's NSIS bundler does not automatically include the DLLs that MSI finds.
; Resolve the runtime beside the compiled executable, including custom target dirs.
!macro NSIS_HOOK_POSTINSTALL
  !searchreplace VIEWMAN_RUNTIME_DIR "${MAINBINARYSRCPATH}" "${MAINBINARYNAME}.exe" ""
  SetOutPath "$INSTDIR"
  File "/oname=DirectML.dll" "${VIEWMAN_RUNTIME_DIR}DirectML.dll"
!macroend

!macro NSIS_HOOK_POSTUNINSTALL
  Delete "$INSTDIR\DirectML.dll"
  RMDir "$INSTDIR"
!macroend
