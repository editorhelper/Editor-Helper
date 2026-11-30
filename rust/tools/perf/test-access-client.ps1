# TCP + actual GUI + DPAPI fixtures; production identities and settings are not used.
param([Parameter(Mandatory=$true)][string]$ReportDir)
$ErrorActionPreference='Stop'
if(Test-Path -LiteralPath $ReportDir){throw 'Use a fresh report folder'}
$root=[IO.Path]::GetFullPath($ReportDir)
$rust=(Resolve-Path "$PSScriptRoot\..\..").Path
New-Item -ItemType Directory -Force "$root\app", "$root\data", "$root\profile", "$root\restricted", "$root\restored" | Out-Null
Copy-Item "$rust\target\debug\EditorHelper.exe" "$root\app\EditorHelper.exe"
Copy-Item "$rust\target\release\editor-helper-server.exe" "$root\app\editor-helper-server.exe"
[IO.File]::WriteAllText("$root\data\catalog.json",'{"resources":[]}')
$port=Get-Random -Minimum 22000 -Maximum 45000
$base="http://127.0.0.1:$port"
foreach($name in @(Get-ChildItem Env: | Where-Object {$_.Name -match '^(TELEGRAM_|EDITORHELPER_|EH_)'} | ForEach-Object {$_.Name})){Remove-Item "Env:$name"}
$env:ASPNETCORE_ENVIRONMENT='Development'
$env:EDITORHELPER_DATA_DIR="$root\data"
$env:EDITORHELPER_LISTEN='127.0.0.1'
$env:EDITORHELPER_PORT="$port"
$env:EDITORHELPER_ENABLE_DEV_LOGIN='true'
$env:EDITORHELPER_RATE_LIMITING='false'
$env:EDITORHELPER_AUTOIMPORT='false'
$env:EDITORHELPER_GITHUB_API_BASE='http://127.0.0.1:1'
$env:TELEGRAM_USE_POLLING='false'
$server=Start-Process "$root\app\editor-helper-server.exe" -PassThru -WindowStyle Hidden -RedirectStandardOutput "$root\server.log" -RedirectStandardError "$root\server.err"
$client=$null
Add-Type -AssemblyName System.Security
function Login($name){
 $c=Invoke-RestMethod "$base/api/v1/auth/dev/start" -Method Post -ContentType application/json -Body (@{displayName=$name}|ConvertTo-Json)
 Invoke-RestMethod "$base/api/v1/auth/dev/complete" -Method Post -ContentType application/json -Body (@{requestId=$c.requestId;code=$c.code}|ConvertTo-Json)
}
function Start-Client($token,$phase,$language,$script){
 [IO.File]::WriteAllBytes("$root\profile\session.bin",[Security.Cryptography.ProtectedData]::Protect([Text.Encoding]::UTF8.GetBytes($token),$null,'CurrentUser'))
 [IO.File]::WriteAllText("$root\profile\settings.json",(@{CatalogSource='remote';ApiBaseUrl=$base;RequireAuthentication=$true;Language=$language;EffectsEnabled=$true}|ConvertTo-Json))
 [IO.File]::WriteAllText("$root\$phase.txt",$script,(New-Object Text.UTF8Encoding $false))
 $env:EDITORHELPER_USER_DATA="$root\profile"
 $env:EH_ALLOW_SECOND_INSTANCE='1';$env:EH_NO_ACTIVATE='1';$env:EH_WINDOW_POS='-1720,200'
 $env:EH_UI_SCRIPT="$root\$phase.txt";$env:EH_SNAPSHOT_DIR="$root\$phase";$env:EH_CAPTURE_LINKS_FILE="$root\links.txt"
 Start-Process "$root\app\EditorHelper.exe" -PassThru -WindowStyle Hidden
}
function Wait-Client($process,$phase){
 if(-not $process.WaitForExit(45000)){Stop-Process -Id $process.Id -Force;throw 'Access UI timeout'}
 if(-not ([IO.File]::ReadAllText("$root\$phase\script.log").Contains('RESULT: PASS'))){throw "UI $phase failed"}
}
try {
 for($i=0;$i -lt 60;$i++){try {if((Invoke-RestMethod "$base/api/v1/health").ok){break}}catch{};Start-Sleep -Milliseconds 100}
 $admin=(Get-Content "$root\data\admin-token.txt" -Raw).Trim()
 Invoke-RestMethod "$base/api/v1/auth/dev/bootstrap-owner" -Method Post -ContentType application/json -Headers @{'X-Admin-Token'=$admin} -Body '{"displayName":"fixture-owner"}' | Out-Null
 $owner=Login 'fixture-owner';$user=Login 'fixture-user'
 $headers=@{Authorization="Bearer $($owner.token)"}
 $path="$base/admin/api/users/$($user.user.id)/status"
 $script=@'
stoponfail
timeout 20000
waitfor ~Ваш доступ к Editor Helper ограничен
snap access-restricted
act Логи
wait 400
snap access-restricted-console
act Закрыть логи
act Поддержка
nojobs
'@
 $client=Start-Client $user.token 'restricted' 'ru' $script
 Start-Sleep -Seconds 2
 Invoke-RestMethod $path -Method Put -ContentType application/json -Headers $headers -Body '{"status":"Banned","reason":"disposable GUI fixture only"}' | Out-Null
 Wait-Client $client 'restricted'
 Invoke-RestMethod $path -Method Put -ContentType application/json -Headers $headers -Body '{"status":"Active","reason":"fixture reviewed"}' | Out-Null
 $fresh=Login 'fixture-user'
 $client=Start-Client $fresh.token 'restored' 'en' @'
stoponfail
timeout 20000
waitfor ~fixture-user
expect Made by dekixh
snap access-restored-en
nojobs
'@
 Wait-Client $client 'restored'
 if(@(Get-Content "$root\links.txt") -notcontains 'https://t.me/editorhelper_support'){throw 'Restricted support URL failed'}
 Write-Output "ACCESS CLIENT TCP/GUI: PASS; English credit PASS; $root"
} finally {
 if($client -and -not $client.HasExited){Stop-Process -Id $client.Id -Force}
 if(-not $server.HasExited){Stop-Process -Id $server.Id -Force}
}
