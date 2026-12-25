; Herausgeberwechsel nach 0.4: Die alte setup.exe hat den Installationsordner
; unter Software\bandcal\BandCal abgelegt, jetzt gilt
; Software\WhiteCapMusic\BandCal. Ohne diese Uebernahme hat die Deinstallation
; der alten Fassung beim Update keinen Ordner und schlaegt fehl.
;
; Schluessel im Klartext statt ${MANUPRODUCTKEY}: Diese Datei wird eingebunden,
; bevor die Vorlage den Wert definiert.
; Nur ASCII verwenden, NSIS liest die Datei ohne BOM in der ANSI-Codepage.

!define MUI_CUSTOMFUNCTION_GUIINIT BandCalMigratePublisherKey

Function BandCalMigratePublisherKey
  ReadRegStr $0 HKCU "Software\WhiteCapMusic\BandCal" ""
  ${If} $0 == ""
    ReadRegStr $0 HKCU "Software\bandcal\BandCal" ""
    ${If} $0 != ""
      ; Immer schreiben, die Deinstallation liest ihren Pfad aus diesem Schluessel.
      WriteRegStr HKCU "Software\WhiteCapMusic\BandCal" "" $0
      ; Nur den Standardordner ersetzen, ein mit /D=<Ordner> gewaehlter bleibt.
      ${If} $INSTDIR == "$LOCALAPPDATA\BandCal"
        StrCpy $INSTDIR $0
      ${EndIf}
    ${EndIf}
  ${EndIf}
FunctionEnd
