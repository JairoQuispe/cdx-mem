#Requires -Version 5.1
param([Parameter(Mandatory)][string]$Source,[Parameter(Mandatory)][string]$Destination)
$ErrorActionPreference = 'Stop'
if (Test-Path -LiteralPath $Destination) { throw 'The relay output already exists.' }
Add-Type -Path $Source -OutputAssembly $Destination -OutputType Library
