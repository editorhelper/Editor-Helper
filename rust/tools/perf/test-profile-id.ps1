# GUI/DPAPI fixtures on a new local DB. No production accounts or Telegram calls.
param([Parameter(Mandatory=$true)][string]$ReportDir,[string]$ClientExe='')
$ErrorActionPreference='Stop'
if([Threading.Thread]::CurrentThread.GetApartmentState() -ne 'STA'){throw 'Run powershell -STA -File test-profile-id.ps1'}
if(Test-Path -LiteralPath $ReportDir){throw 'Use a fresh report directory'}
$root=[IO.Path]::GetFullPath($ReportDir)
$rust=(Resolve-Path "$PSScriptRoot\..\..").Path
New-Item -ItemType Directory -Force "$root\app", "$root\data", "$root\profile" | Out-Null
if(-not $ClientExe){$ClientExe="$rust\target\debug\EditorHelper.exe"}
Copy-Item -LiteralPath $ClientExe -Destination "$root\app\EditorHelper.exe"
Copy-Item "$rust\target\release\editor-helper-server.exe" "$root\app\editor-helper-server.exe"
[IO.File]::WriteAllText("$root\data\catalog.json",'{"resources":[]}')
foreach($name in @(Get-ChildItem Env: | Where-Object {$_.Name -match '^(TELEGRAM_|EDITORHELPER_|EH_)'} | ForEach-Object {$_.Name})){Remove-Item "Env:$name"}
$port=Get-Random -Minimum 22000 -Maximum 45000;$base="http://127.0.0.1:$port"
$env:ASPNETCORE_ENVIRONMENT='Development';$env:EDITORHELPER_DATA_DIR="$root\data"
$env:EDITORHELPER_LISTEN='127.0.0.1';$env:EDITORHELPER_PORT="$port"
$env:EDITORHELPER_ENABLE_DEV_LOGIN='true';$env:EDITORHELPER_RATE_LIMITING='false';$env:EDITORHELPER_AUTOIMPORT='false'
$env:EDITORHELPER_GITHUB_API_BASE='http://127.0.0.1:1';$env:TELEGRAM_USE_POLLING='false'
$server=$null
$client=$null
Add-Type -AssemblyName System.Security,System.Windows.Forms
$existing=[Windows.Forms.Clipboard]::GetDataObject();$saved=New-Object Windows.Forms.DataObject
if($existing){foreach($format in $existing.GetFormats($false)){$value=$existing.GetData($format,$false);if($null -eq $value){throw 'Cannot preserve existing clipboard'};$saved.SetData($format,$false,$value)}}
function Login($name){
 $c=Invoke-RestMethod "$base/api/v1/auth/dev/start" -Method Post -ContentType application/json -Body (@{displayName=$name}|ConvertTo-Json)
 Invoke-RestMethod "$base/api/v1/auth/dev/complete" -Method Post -ContentType application/json -Body (@{requestId=$c.requestId;code=$c.code}|ConvertTo-Json)
}
function Set-FixtureTelegram($id,$telegram){
 # Populate only this disposable DB; dev login deliberately cannot impersonate a Telegram account.
 python -c "import sqlite3,sys; c=sqlite3.connect(sys.argv[1]); c.execute('UPDATE users SET telegram_id=? WHERE id=?',(int(sys.argv[3]) if sys.argv[3]!='0' else None,int(sys.argv[2]))); c.commit(); c.close()" "$root\data\identity.db" $id $telegram
 if($LASTEXITCODE -ne 0){throw 'Fixture seed failed'}
}
function Run-Profile($phase,$token,$script,$expected,$preserveSession=$false,$language='ru'){
 New-Item -ItemType Directory -Path "$root\$phase" | Out-Null
 if(-not $preserveSession){[IO.File]::WriteAllBytes("$root\profile\session.bin",[Security.Cryptography.ProtectedData]::Protect([Text.Encoding]::UTF8.GetBytes($token),$null,'CurrentUser'))}
 [IO.File]::WriteAllText("$root\profile\settings.json",(@{CatalogSource='remote';ApiBaseUrl=$base;Language=$language;EffectsEnabled=$true}|ConvertTo-Json))
 [IO.File]::WriteAllText("$root\$phase.txt",$script,(New-Object Text.UTF8Encoding $false))
 $env:EDITORHELPER_USER_DATA="$root\profile";$env:EH_ALLOW_SECOND_INSTANCE='1';$env:EH_NO_ACTIVATE='1';$env:EH_WINDOW_POS='-1720,379'
 $env:EH_UI_SCRIPT="$root\$phase.txt";$env:EH_SNAPSHOT_DIR="$root\$phase"
 $script:client=Start-Process "$root\app\EditorHelper.exe" -PassThru -WindowStyle Hidden
 if(-not $client.WaitForExit(45000)){Stop-Process -Id $client.Id -Force;throw "UI timeout: $phase"}
 if(-not ([IO.File]::ReadAllText("$root\$phase\script.log").Contains('RESULT: PASS'))){throw "UI scenario failed: $phase"}
 if($expected -and [Windows.Forms.Clipboard]::GetText() -ne $expected){throw "Clipboard identity mismatch: $phase"}
 Write-Output "PASS: $phase"
}
try {
 $server=Start-Process "$root\app\editor-helper-server.exe" -PassThru -WindowStyle Hidden -RedirectStandardOutput "$root\server.log" -RedirectStandardError "$root\server.err"
 for($i=0;$i -lt 60;$i++){try{if((Invoke-RestMethod "$base/api/v1/health").ok){break}}catch{};Start-Sleep -Milliseconds 100}
 $admin=(Get-Content "$root\data\admin-token.txt" -Raw).Trim()
 Invoke-RestMethod "$base/api/v1/auth/dev/bootstrap-owner" -Method Post -ContentType application/json -Headers @{'X-Admin-Token'=$admin} -Body '{"displayName":"profile-fixture-a"}' | Out-Null
 $a=Login 'profile-fixture-a';$b=Login 'profile-fixture-b'
 Set-FixtureTelegram $a.user.id '4503599627370495';Set-FixtureTelegram $b.user.id '1234567890123'
 $profileA=@'
stoponfail
timeout 20000
waitfor profile-fixture-a
act profile-fixture-a
expect Telegram ID: 4503599627370495
act Скопировать Telegram ID
waitfor Скопировано
wait 500
snap profile-id
resize 900 558
wait 400
snap profile-id-narrow
nojobs
'@
 Run-Profile 'initial' $a.token $profileA '4503599627370495'
 # Reopen the same DPAPI token without rewriting session.bin.
 Run-Profile 'restart' $a.token ($profileA+"`nact Выйти из аккаунта`nwait 600`ngone Telegram ID: 4503599627370495`nexpect Войти`n") '4503599627370495' $true
 # New server-issued session for the same fixture account, then restore its Telegram link.
 Set-FixtureTelegram $a.user.id '0';$again=Login 'profile-fixture-a';Set-FixtureTelegram $a.user.id '4503599627370495'
 if($again.user.id -ne $a.user.id){throw 'Fixture identity changed'}
 Run-Profile 'reauthorized' $again.token $profileA '4503599627370495'
 # Populate Owner sponsorship only in this disposable database. Production proof is
 # covered separately by owner_multiaccount_policy_is_enforced_over_http.
 $fixtureDevice=[Text.Encoding]::UTF8.GetString([Security.Cryptography.ProtectedData]::Unprotect([IO.File]::ReadAllBytes("$root\profile\device.key"),$null,'CurrentUser'))
 python -c "import sqlite3,hashlib,sys,datetime; c=sqlite3.connect(sys.argv[1]); h=lambda s:hashlib.sha256(s.encode()).hexdigest().upper(); owner,member,device=h(sys.argv[2]),h(sys.argv[3]),h(sys.argv[4]); now=datetime.datetime.now(datetime.timezone.utc).isoformat(); c.execute('INSERT OR REPLACE INTO devices(user_id,device_id_hash,device_label,bound_at,last_seen_at) VALUES(?,?,?,?,?)',(int(sys.argv[5]),device,'fixture',now,now)); c.executemany('INSERT OR REPLACE INTO session_scopes(token_hash,device_hash,owner_hash) VALUES(?,?,?)',[(owner,device,owner),(member,device,owner)]); c.commit(); c.close()" "$root\data\identity.db" $again.token $b.token $fixtureDevice $a.user.id
 if($LASTEXITCODE -ne 0){throw 'Fixture Owner scope seed failed'}
 $profileB=$profileA.Replace('profile-fixture-a','profile-fixture-b').Replace('4503599627370495','1234567890123')
 Run-Profile 'second-account' $b.token $profileB '1234567890123'
 $switch=@'
stoponfail
timeout 20000
waitfor profile-fixture-b
act profile-fixture-b
expect Telegram ID: 1234567890123
act ~profile-fixture-a
waitfor profile-fixture-a
act profile-fixture-a
expect Telegram ID: 4503599627370495
act Скопировать Telegram ID
waitfor Скопировано
wait 400
snap switched-account
nojobs
'@
 Run-Profile 'switch-account' $b.token $switch '4503599627370495' $true
 Run-Profile 'english' $again.token ($profileA.Replace('Скопировать Telegram ID','Copy Telegram ID').Replace('Скопировано','Copied')) '4503599627370495' $false 'en'
 $local=Login 'profile-fixture-local'
 Run-Profile 'no-telegram' $local.token @'
stoponfail
timeout 20000
waitfor profile-fixture-local
act profile-fixture-local
absent ~Telegram ID:
absent Скопировать Telegram ID
wait 400
snap no-telegram-id
nojobs
'@ ''
 Write-Output "PROFILE TELEGRAM ID: PASS; native clipboard restored; $root"
} finally {
 if($client -and -not $client.HasExited){Stop-Process -Id $client.Id -Force}
 if($server -and -not $server.HasExited){Stop-Process -Id $server.Id -Force}
 if($existing){[Windows.Forms.Clipboard]::SetDataObject($saved,$true)}else{[Windows.Forms.Clipboard]::Clear()}
}
