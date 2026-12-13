# Searches the Windows application log for crashes of the app.

# The original C++ app has the same script; the exe name is the only
# difference.

param(
    [string]$Exe = "snapall_v2.exe",
    [int]$Minutes = 15
)

$ErrorActionPreference = "Stop"

$since = (Get-Date).AddMinutes(-$Minutes)

Write-Host "== crash events of $Exe in the last $Minutes minutes"

$events = @()
try {
    $events = Get-WinEvent -FilterHashtable @{
        LogName   = 'Application'
        Id        = 1000, 1001
        StartTime = $since
    } -ErrorAction Stop
}
catch {
    # "No events were found" is an error in Get-WinEvent; anything else is a
    # real problem and has to be visible (the original's pitfall 49).
    if ($_.Exception.Message -notmatch "No events were found") {
        Write-Host "FAIL the-event-log-could-not-be-read"
        Write-Host $_.Exception.Message
        exit 1
    }
}

$crashes = @($events | Where-Object { $_.Message -match [regex]::Escape($Exe) })

if ($crashes.Count -eq 0) {
    Write-Host "PASS no-crash-event"
    exit 0
}

Write-Host "FAIL crash-events-found count=$($crashes.Count)"
foreach ($event in $crashes) {
    Write-Host ""
    Write-Host "--- $($event.TimeCreated) id=$($event.Id)"
    Write-Host $event.Message
}
exit 1
