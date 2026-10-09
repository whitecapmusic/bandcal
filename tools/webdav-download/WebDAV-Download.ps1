<#
.SYNOPSIS
    Lädt Dateien von einem WebDAV-/HTTPS-Server anhand einer TXT-Liste (eine URL pro Zeile) herunter.

.DESCRIPTION
    Interaktives Massen-Download-Skript:
      1. Fragt nach der TXT-Datei mit den Links (eine URL pro Zeile; leere Zeilen und Zeilen mit # werden ignoriert)
      2. Fragt nach dem Zielverzeichnis (wird bei Bedarf angelegt)
      3. Fragt nach der Anmeldung (keine / Benutzername+Passwort / aktuelle Windows-Anmeldung)
      4. Fragt, was mit bereits vorhandenen Dateien passieren soll
      5. Lädt alle Dateien herunter, zeigt Fortschritt und eine Zusammenfassung
    Fehlgeschlagene Links werden in "fehlgeschlagen_<Zeitstempel>.txt" im Zielordner gespeichert
    und können direkt als neue Liste verwendet werden.

    Läuft unter Windows PowerShell 5.1 und PowerShell 7+.

.PARAMETER ListFile
    Optional: Pfad zur TXT-Datei. Fehlt er, wird interaktiv gefragt.

.PARAMETER TargetDir
    Optional: Zielverzeichnis. Fehlt es, wird interaktiv gefragt.

.PARAMETER Retries
    Anzahl zusätzlicher Versuche pro Datei bei Fehlern (Standard: 2).

.EXAMPLE
    powershell -ExecutionPolicy Bypass -File .\WebDAV-Download.ps1

.EXAMPLE
    .\WebDAV-Download.ps1 -ListFile C:\temp\links.txt -TargetDir D:\Downloads
#>
[CmdletBinding()]
param(
    [string]$ListFile,
    [string]$TargetDir,
    [ValidateRange(0, 10)]
    [int]$Retries = 2
)

$ErrorActionPreference = 'Stop'
# Der Fortschrittsbalken von Invoke-WebRequest bremst PS 5.1 massiv aus
$ProgressPreference = 'SilentlyContinue'

if ($PSVersionTable.PSVersion.Major -lt 6) {
    # Windows PowerShell 5.1 spricht standardmäßig teils noch kein TLS 1.2
    [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
}

# ---------------------------------------------------------------------------
# Hilfsfunktionen
# ---------------------------------------------------------------------------

function Remove-Quotes([string]$Text) {
    # "Als Pfad kopieren" im Explorer liefert Pfade in Anführungszeichen
    return $Text.Trim().Trim('"').Trim("'").Trim()
}

function Read-Choice([string]$Prompt, [string[]]$Allowed, [string]$Default) {
    while ($true) {
        $answer = (Read-Host "$Prompt [Standard: $Default]").Trim()
        if ([string]::IsNullOrEmpty($answer)) { return $Default }
        if ($Allowed -contains $answer.ToUpper()) { return $answer.ToUpper() }
        Write-Host "  Ungültige Eingabe. Erlaubt: $($Allowed -join ', ')" -ForegroundColor Yellow
    }
}

function Read-YesNo([string]$Prompt, [bool]$Default = $true) {
    $def = if ($Default) { 'J' } else { 'N' }
    return (Read-Choice "$Prompt (J/N)" @('J', 'N', 'Y') $def) -ne 'N'
}

function Get-SafeFileName([Uri]$Uri, [int]$Index) {
    $name = $Uri.Segments[-1]
    try { $name = [Uri]::UnescapeDataString($name) } catch { }
    $name = $name.Trim('/').Trim()
    if ([string]::IsNullOrWhiteSpace($name)) { $name = "download_$Index" }
    foreach ($c in [IO.Path]::GetInvalidFileNameChars()) {
        $name = $name.Replace([string]$c, '_')
    }
    return $name
}

function Get-UniquePath([string]$Dir, [string]$FileName) {
    $base = [IO.Path]::GetFileNameWithoutExtension($FileName)
    $ext  = [IO.Path]::GetExtension($FileName)
    $n = 1
    do {
        $candidate = Join-Path $Dir ("{0} ({1}){2}" -f $base, $n, $ext)
        $n++
    } while ((Test-Path -LiteralPath $candidate) -or $script:usedPaths.Contains($candidate))
    return $candidate
}

function Get-ErrorText($ErrorRecord) {
    $resp = $ErrorRecord.Exception.Response
    if ($null -ne $resp) {
        try {
            $code = [int]$resp.StatusCode
            $hint = switch ($code) {
                401 { 'Nicht angemeldet / falsche Zugangsdaten' }
                403 { 'Zugriff verweigert' }
                404 { 'Datei nicht gefunden' }
                405 { 'Methode nicht erlaubt (Link zeigt evtl. auf einen Ordner?)' }
                default { $resp.StatusDescription }
            }
            return "HTTP $code - $hint"
        } catch { }
    }
    return $ErrorRecord.Exception.Message
}

# ---------------------------------------------------------------------------
# 1. Linkliste
# ---------------------------------------------------------------------------

Write-Host ''
Write-Host '=============================================' -ForegroundColor Cyan
Write-Host '        WebDAV Massen-Download'                 -ForegroundColor Cyan
Write-Host '=============================================' -ForegroundColor Cyan
Write-Host ''

while ($true) {
    if ([string]::IsNullOrWhiteSpace($ListFile)) {
        $ListFile = Read-Host 'Pfad zur TXT-Datei mit den Links (eine URL pro Zeile)'
    }
    $ListFile = Remove-Quotes $ListFile
    if ($ListFile -and (Test-Path -LiteralPath $ListFile -PathType Leaf)) { break }
    Write-Host "  Datei nicht gefunden: '$ListFile'" -ForegroundColor Yellow
    $ListFile = $null
}

$entries = New-Object System.Collections.Generic.List[object]
$invalid = 0
$lineNo  = 0
foreach ($line in (Get-Content -LiteralPath $ListFile -Encoding UTF8)) {
    $lineNo++
    $url = $line.Trim().Trim([char]0xFEFF).Trim('"').Trim()
    if ($url -eq '' -or $url.StartsWith('#')) { continue }

    # WebDAV-Schemata einiger Clients auf HTTP(S) abbilden
    $url = $url -replace '^davs://', 'https://' -replace '^webdavs://', 'https://' `
                -replace '^dav://', 'http://'   -replace '^webdav://', 'http://'

    $uri = $null
    if ([Uri]::TryCreate($url, [UriKind]::Absolute, [ref]$uri) -and ($uri.Scheme -eq 'http' -or $uri.Scheme -eq 'https')) {
        $entries.Add([pscustomobject]@{ Line = $lineNo; Uri = $uri; Raw = $url })
    } else {
        Write-Host "  Zeile ${lineNo}: keine gültige URL, wird übersprungen -> $line" -ForegroundColor Yellow
        $invalid++
    }
}

if ($entries.Count -eq 0) {
    Write-Host 'Keine gültigen Links in der Datei gefunden. Abbruch.' -ForegroundColor Red
    exit 1
}
Write-Host ("  {0} gültige Link(s) gefunden{1}." -f $entries.Count, $(if ($invalid) { ", $invalid ungültige übersprungen" } else { '' })) -ForegroundColor Green
Write-Host ''

# ---------------------------------------------------------------------------
# 2. Zielverzeichnis
# ---------------------------------------------------------------------------

while ($true) {
    if ([string]::IsNullOrWhiteSpace($TargetDir)) {
        $TargetDir = Read-Host 'Zielverzeichnis für die Downloads'
    }
    $TargetDir = Remove-Quotes $TargetDir
    if ([string]::IsNullOrWhiteSpace($TargetDir)) { continue }

    if (Test-Path -LiteralPath $TargetDir -PathType Container) { break }
    if (Test-Path -LiteralPath $TargetDir -PathType Leaf) {
        Write-Host '  Das ist eine Datei, kein Verzeichnis.' -ForegroundColor Yellow
    } elseif (Read-YesNo "  Verzeichnis '$TargetDir' existiert nicht. Anlegen?") {
        try {
            New-Item -ItemType Directory -Path $TargetDir -Force | Out-Null
            break
        } catch {
            Write-Host "  Konnte Verzeichnis nicht anlegen: $($_.Exception.Message)" -ForegroundColor Red
        }
    }
    $TargetDir = $null
}
$TargetDir = (Resolve-Path -LiteralPath $TargetDir).ProviderPath
Write-Host ''

# ---------------------------------------------------------------------------
# 3. Anmeldung
# ---------------------------------------------------------------------------

Write-Host 'Anmeldung am Server:'
Write-Host '  [1] Keine Anmeldung (öffentliche Links)'
Write-Host '  [2] Benutzername und Passwort'
Write-Host '  [3] Aktuelle Windows-Anmeldung (z. B. SharePoint / IIS im Firmennetz)'
$authMode = Read-Choice 'Auswahl' @('1', '2', '3') '2'

$webParams = @{ UseBasicParsing = $true; ErrorAction = 'Stop' }
switch ($authMode) {
    '2' {
        $user = ''
        while ([string]::IsNullOrWhiteSpace($user)) { $user = Read-Host '  Benutzername' }
        $pass = Read-Host '  Passwort' -AsSecureString
        $webParams.Credential = New-Object System.Management.Automation.PSCredential($user.Trim(), $pass)
    }
    '3' { $webParams.UseDefaultCredentials = $true }
}
Write-Host ''

# ---------------------------------------------------------------------------
# 4. Umgang mit vorhandenen Dateien
# ---------------------------------------------------------------------------

Write-Host 'Wenn eine Datei im Zielverzeichnis bereits existiert:'
Write-Host '  [U] Überschreiben'
Write-Host '  [S] Überspringen'
Write-Host '  [N] Neu nummerieren (datei (1).docx)'
$existingMode = Read-Choice 'Auswahl' @('U', 'S', 'N') 'S'
Write-Host ''

if (-not (Read-YesNo ("{0} Datei(en) nach '{1}' herunterladen. Starten?" -f $entries.Count, $TargetDir))) {
    Write-Host 'Abgebrochen.'
    exit 0
}
Write-Host ''

# ---------------------------------------------------------------------------
# 5. Download
# ---------------------------------------------------------------------------

$script:usedPaths = New-Object 'System.Collections.Generic.HashSet[string]' ([StringComparer]::OrdinalIgnoreCase)
$ok = 0; $skipped = 0
$failed = New-Object System.Collections.Generic.List[object]
$total = $entries.Count
$i = 0
$sw = [Diagnostics.Stopwatch]::StartNew()

foreach ($e in $entries) {
    $i++
    $fileName = Get-SafeFileName $e.Uri $i
    $dest = Join-Path $TargetDir $fileName
    $prefix = "[{0,$($total.ToString().Length)}/{1}]" -f $i, $total

    Write-Progress -Id 1 -Activity 'WebDAV-Download' -Status "$i von $total : $fileName" -PercentComplete ([int](($i - 1) / $total * 100))

    # Gleicher Dateiname mehrfach in der Liste -> immer nummerieren, nie gegenseitig überschreiben
    if ($script:usedPaths.Contains($dest)) {
        $dest = Get-UniquePath $TargetDir $fileName
    } elseif (Test-Path -LiteralPath $dest) {
        # Kein switch hier: "continue" in einem switch würde nur den switch verlassen
        if ($existingMode -eq 'S') {
            Write-Host "$prefix übersprungen (existiert): $fileName" -ForegroundColor DarkGray
            $skipped++
            [void]$script:usedPaths.Add($dest)
            continue
        }
        if ($existingMode -eq 'N') { $dest = Get-UniquePath $TargetDir $fileName }
    }
    [void]$script:usedPaths.Add($dest)

    $tmp = "$dest.part"
    $attempt = 0
    $done = $false
    $lastError = $null
    while (-not $done -and $attempt -le $Retries) {
        $attempt++
        try {
            Invoke-WebRequest @webParams -Uri $e.Uri -OutFile $tmp
            Move-Item -LiteralPath $tmp -Destination $dest -Force
            $done = $true
        } catch {
            $lastError = Get-ErrorText $_
            if (Test-Path -LiteralPath $tmp) { Remove-Item -LiteralPath $tmp -Force -ErrorAction SilentlyContinue }
            # Bei Auth-/Nicht-gefunden-Fehlern bringt ein erneuter Versuch nichts
            if ($lastError -match '^HTTP (401|403|404|405)') { break }
            if ($attempt -le $Retries) { Start-Sleep -Seconds ([Math]::Pow(2, $attempt)) }
        }
    }

    if ($done) {
        $size = (Get-Item -LiteralPath $dest).Length
        $sizeText = if ($size -ge 1MB) { '{0:N1} MB' -f ($size / 1MB) } else { '{0:N0} KB' -f [Math]::Ceiling($size / 1KB) }
        Write-Host "$prefix OK   $([IO.Path]::GetFileName($dest))  ($sizeText)" -ForegroundColor Green
        $ok++
    } else {
        Write-Host "$prefix FEHLER $fileName -> $lastError" -ForegroundColor Red
        $failed.Add([pscustomobject]@{ Url = $e.Raw; Fehler = $lastError })
        [void]$script:usedPaths.Remove($dest)
    }
}
Write-Progress -Id 1 -Activity 'WebDAV-Download' -Completed
$sw.Stop()

# ---------------------------------------------------------------------------
# 6. Zusammenfassung
# ---------------------------------------------------------------------------

Write-Host ''
Write-Host '=============================================' -ForegroundColor Cyan
Write-Host ("  Erfolgreich:   {0}" -f $ok) -ForegroundColor Green
Write-Host ("  Übersprungen:  {0}" -f $skipped) -ForegroundColor DarkGray
Write-Host ("  Fehlgeschlagen:{0,2}" -f $failed.Count) -ForegroundColor $(if ($failed.Count) { 'Red' } else { 'Green' })
Write-Host ("  Dauer:         {0:mm\:ss} min" -f $sw.Elapsed)
Write-Host '=============================================' -ForegroundColor Cyan

if ($failed.Count -gt 0) {
    $failFile = Join-Path $TargetDir ("fehlgeschlagen_{0:yyyyMMdd_HHmmss}.txt" -f (Get-Date))
    $lines = @('# Fehlgeschlagene Downloads - diese Datei kann direkt erneut als Linkliste verwendet werden')
    foreach ($f in $failed) { $lines += "# $($f.Fehler)"; $lines += $f.Url }
    [IO.File]::WriteAllLines($failFile, $lines, (New-Object System.Text.UTF8Encoding($false)))
    Write-Host ''
    Write-Host "Fehlgeschlagene Links gespeichert in: $failFile" -ForegroundColor Yellow
}

Write-Host ''
if (Read-YesNo 'Zielverzeichnis jetzt öffnen?' $false) {
    Invoke-Item -LiteralPath $TargetDir
}

if ($failed.Count -gt 0) { exit 2 } else { exit 0 }
