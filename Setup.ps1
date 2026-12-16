param([string]$Game,[string]$Vodka,[string]$PMX,[string]$Asi,[string]$Core,[string]$Python,[switch]$InstallPackages)
function Read-Checksum($path){
 $sha=[Security.Cryptography.SHA256]::Create()
 $f=[IO.File]::OpenRead($path)
 try{return [BitConverter]::ToString($sha.ComputeHash($f)).Replace('-','')}finally{$f.Dispose();$sha.Dispose()}
}
$ErrorActionPreference='Stop'
Set-Location -LiteralPath $PSScriptRoot
$local=Join-Path $PSScriptRoot 'local'
if(Get-Process vodka -ErrorAction SilentlyContinue){throw 'Close Vodka before setup.'}
if(Test-Path -LiteralPath "$local\pending.json"){throw 'Run Restore.cmd before changing setup.'}
function Choose-File($path,$title,$pattern){
 if(!$path -or !(Test-Path -LiteralPath $path -PathType Leaf)){
  Add-Type -AssemblyName System.Windows.Forms
  $pick=New-Object System.Windows.Forms.OpenFileDialog
  $pick.Title=$title
  $pick.Filter="$pattern|$pattern"
  if($pick.ShowDialog() -ne 'OK'){throw 'Setup cancelled.'}
  $path=$pick.FileName
  $pick.Dispose()
 }
 return (Get-Item -LiteralPath $path).FullName
}
function Require-FileHash($path,$hash){
 if((Read-Checksum $path) -ne $hash){throw "Unsupported or changed file: $path. See README.md for versions."}
}
$Game=Choose-File $Game 'Select the Xbox 1.0.2.1 game executable' 'game_scarlett_master.exe'
Require-FileHash $Game 'E95020B2FA4A721DB3DF59FDECF75621730AC559D8835252F6C3B658D5A08993'
$Vodka=Choose-File $Vodka 'Select your existing Vodka RDNA 1.4.0 executable' 'vodka.exe'
$base=Split-Path -LiteralPath $Vodka
if($base -eq $local){throw 'Select the original Vodka installation.'}
if(!$Asi){$Asi=Join-Path $base 'mods\viper_asi.dll'}
if(!$Core){$Core=Join-Path $base 'VIper\core\viper_core.dll'}
$Asi=Choose-File $Asi 'Select VIper 0.3.9 viper_asi.dll' 'viper_asi.dll'
$Core=Choose-File $Core 'Select VIper 0.3.9 viper_core.dll' 'viper_core.dll'
Require-FileHash $Asi '399A1FD2CB6E2A8846B60C3964208DC3FB688A5B845C9FE6FCD1F2A1F89A5D6A'
Require-FileHash $Core '1B99FF626C6DE6A3520E4BB0C2ABED572AE4528ED3AB8E16D98380FCB787AAD8'
$PMX=Choose-File $PMX 'Select Holo PantsVer (Original Size).pmx beside its tex folder' '*.pmx'
Require-FileHash $PMX '949A642BEE4ECEC71393CA90BD1B2180DE41DDC8D7EF33FE72C0F13D1B0B3497'
foreach($dir in 'models','mods','VIper\core','VIper\mods','D3D12','fsr'){
 [IO.Directory]::CreateDirectory((Join-Path $local $dir))|Out-Null
}
if(!$Python){
 $Python="$local\python\Scripts\python.exe"
 if(!(Test-Path -LiteralPath $Python)){
  if(!(Get-Command py.exe -ErrorAction SilentlyContinue)){throw 'Install 64-bit Python 3.13 with the Python launcher, then rerun setup.'}
  & py.exe -3.13 -m venv "$local\python"
  if($LASTEXITCODE){throw 'Could not create the Python 3.13 environment.'}
 }
 if(!$InstallPackages -and (Read-Host 'Install NumPy and Pillow from PyPI into the local environment? [Y/N]') -ne 'y'){throw 'Conversion cancelled.'}
 $InstallPackages=$true
}
if($InstallPackages){
 & $Python -m pip install --disable-pip-version-check --only-binary=:all: -r "$PSScriptRoot\converter\requirements.txt"
 if($LASTEXITCODE){throw 'Python dependency installation failed.'}
}
& $Python -B -X utf8 "$PSScriptRoot\converter\build.py" $PMX "$local\models"
if($LASTEXITCODE){throw 'Conversion failed. Check the PMX and tex folder.'}
$shaders=Get-ChildItem -LiteralPath "$base\shader-replace" -File
if(!($shaders|Where-Object Extension -eq '.dxil')){throw 'Missing the Vodka shader-replace folder.'}
[IO.Directory]::CreateDirectory("$local\shader-replace")|Out-Null
foreach($shader in $shaders){Copy-Item -LiteralPath $shader.FullName -Destination "$local\shader-replace" -Force}
foreach($file in 'SDL3.dll','D3D12\D3D12Core.dll','fsr\amd_fidelityfx_loader_dx12.dll','fsr\amd_fidelityfx_upscaler_dx12.dll','fsr\amd_fidelityfx_framegeneration_dx12.dll'){
 Copy-Item -LiteralPath "$base\$file" -Destination "$local\$file" -Force
}
Copy-Item -LiteralPath $Asi -Destination "$local\mods\viper_asi.dll" -Force
Copy-Item -LiteralPath $Core -Destination "$local\VIper\core\viper_core.dll" -Force
Copy-Item -LiteralPath "$PSScriptRoot\runtime\vodka.exe" -Destination "$local\vodka.exe" -Force
Copy-Item -LiteralPath "$PSScriptRoot\mod\viper_model_replacement.dll" -Destination "$local\VIper\mods\viper_model_replacement.dll" -Force
$Game|Set-Content -LiteralPath "$local\game.txt" -Encoding UTF8
Write-Host 'Setup complete. Double-click Play Holo.cmd.'
