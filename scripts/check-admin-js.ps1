# Проверяет, что скрипт веб-админки парсится. Однажды в index.html потерялась
# строка с объявлением функции, и вся страница молча перестала работать.
# Нужен node (на windows-latest в CI он есть).

$ErrorActionPreference = 'Stop'

$html = Join-Path $PSScriptRoot '..\Editor Helper Server\EditorHelper.Server\wwwroot\index.html'
$text = Get-Content $html -Raw -Encoding UTF8

if ($text -notmatch '(?s)<script>(.*)</script>') { throw 'No <script> block in index.html' }

$js = Join-Path ([IO.Path]::GetTempPath()) ('eh-admin-' + [Guid]::NewGuid().ToString('N') + '.js')
try {
    [IO.File]::WriteAllText($js, $Matches[1], [Text.UTF8Encoding]::new($false))
    node --check $js
    if ($LASTEXITCODE -ne 0) { throw 'Admin panel script has a syntax error' }
    Write-Host 'admin panel script: syntax ok'
}
finally {
    Remove-Item $js -ErrorAction SilentlyContinue
}
