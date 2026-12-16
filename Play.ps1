param([switch]$Restore,[switch]$CheckOnly)
function Read-Checksum($path){
 $sha=[Security.Cryptography.SHA256]::Create()
 $f=[IO.File]::OpenRead($path)
 try{return [BitConverter]::ToString($sha.ComputeHash($f)).Replace('-','')}finally{$f.Dispose();$sha.Dispose()}
}
$ErrorActionPreference='Stop'
$local=Join-Path $PSScriptRoot 'local'
if(!(Test-Path -LiteralPath "$local\game.txt")){throw 'Run Setup.cmd first.'}
$game=[IO.File]::ReadAllText("$local\game.txt").Trim()
if(Get-Process vodka -ErrorAction SilentlyContinue){throw 'Close the running game first.'}
$mods=Join-Path (Split-Path -LiteralPath $game) 'mods'
$pending="$local\pending.json"
$files=[ordered]@{'models\Holo.glb'="$local\models\Holo.glb";'models\Holo.tex'="$local\models\Holo.tex";'viper_model_replacement.toml'="$PSScriptRoot\mod\viper_model_replacement.toml"}
function File-Hash($path){if(Test-Path -LiteralPath $path -PathType Leaf){return (Read-Checksum $path)};return ''}
function Restore-HoloFiles {
 if(!(Test-Path -LiteralPath $pending)){return}
 $plan=Get-Content -LiteralPath $pending -Raw|ConvertFrom-Json
 if($plan.game -ne $game -or $plan.folder -notmatch '^backup-[0-9]+$'){throw 'Unexpected recovery paths. Check local backups.'}
 foreach($item in $plan.files){
  if(!$files.Contains($item.name)){throw 'Unknown recovery file.'}
  $dest=Join-Path $mods $item.name
  $now=File-Hash $dest
  if($now -eq $item.old){continue}
  if($now -ne $item.new){throw "File changed during play. Keep a copy and check backups before restoring $dest"}
  if($item.old){
   $backup=Join-Path "$local\$($plan.folder)" $item.name
   if((File-Hash $backup) -ne $item.old){throw 'Backup verification failed.'}
   Copy-Item -LiteralPath $backup -Destination $dest -Force
  }else{Remove-Item -LiteralPath $dest}
  if((File-Hash $dest) -ne $item.old){throw "Restore failed for $dest"}
 }
 Remove-Item -LiteralPath $pending
 Write-Host 'Previous mod files restored.'
}
if($Restore){Restore-HoloFiles;return}
if(Test-Path -LiteralPath $pending){throw 'Run Restore.cmd after closing the game.'}
if((File-Hash $game) -ne 'E95020B2FA4A721DB3DF59FDECF75621730AC559D8835252F6C3B658D5A08993'){throw 'Unsupported game build. Run Setup.cmd again.'}
foreach($file in 'vodka.exe','mods\viper_asi.dll','VIper\core\viper_core.dll','VIper\mods\viper_model_replacement.dll'){
 if(!(Test-Path -LiteralPath "$local\$file" -PathType Leaf)){throw "Missing $file. Run Setup.cmd again."}
}
$stamp='backup-'+(Get-Date -Format yyyyMMddHHmmssfff)
$changes=@()
foreach($key in $files.Keys){
 $dest=Join-Path $mods $key
 $new=File-Hash $files[$key]
 if(!$new){throw "Missing $key. Rerun Setup.cmd."}
 $old=File-Hash $dest
 if($new -eq $old){continue}
 $changes+=@{name=$key;old=$old;new=$new}
}
if($CheckOnly){Write-Host "Ready. $($changes.Count) temporary file changes.";return}
if($changes.Count){
 [IO.Directory]::CreateDirectory("$local\$stamp\models")|Out-Null
 [IO.Directory]::CreateDirectory("$mods\models")|Out-Null
 foreach($item in $changes){
  if($item.old){
   $bak=Join-Path "$local\$stamp" $item.name
   Copy-Item -LiteralPath (Join-Path $mods $item.name) -Destination $bak
   if((File-Hash $bak) -ne $item.old){throw 'Backup verification failed.'}
  }
 }
 @{game=$game;folder=$stamp;files=$changes}|ConvertTo-Json -Depth 4|Set-Content -LiteralPath $pending -Encoding UTF8
}
try{
 foreach($item in $changes){
  $dest=Join-Path $mods $item.name
  if((File-Hash $dest) -ne $item.old){throw 'Files changed while starting.'}
  Copy-Item -LiteralPath $files[$item.name] -Destination $dest -Force
  if((File-Hash $dest) -ne $item.new){throw "Failed to stage $dest"}
 }
 $env:VIPER_HOME="$local\VIper"
 $env:LARP_DATA_DIR="$env:APPDATA\app.vglalala.vodka-rdna\data"
 $env:LARP_CACHE_DIR="$env:APPDATA\app.vglalala.vodka-rdna\cache"
 $env:LARP_FSR_PATH="$local\fsr"
 $env:LARP_RT='hardware'
 $env:LARP_RESOLUTION='1920x1080'
 $env:LARP_SUBRENDER_WORKERS='8'
 $env:LARP_ASYNC_COMPUTE='0'
 $env:LARP_SKIP_INTRO='1'
 $env:LARP_ANTI_LAG='off'
 $env:LARP_FRAME_GENERATION='off'
 $env:LARP_FSR_FG_PROXY='0'
 $env:LARP_FRAME_RATE='30'
 $env:LARP_NO_MODS=$null
 $env:LARP_MODS_DIR=$null
 Set-Location -LiteralPath $local
 Write-Host 'Keep this window open while playing.'
 & "$local\vodka.exe" run $game --execute --console series-x
 if($LASTEXITCODE){throw "Vodka exit code $LASTEXITCODE"}
}finally{if(!(Get-Process vodka -ErrorAction SilentlyContinue)){Restore-HoloFiles}}
