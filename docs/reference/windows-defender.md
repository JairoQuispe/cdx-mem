# cdx-mem 0.11.5 para Windows x64

## Actualizar desde GitHub

La primera actualización desde 0.11.2 o anterior se puede hacer con un solo archivo. Descarga [manage-memory.ps1](https://github.com/JairoQuispe/cdx-mem/releases/latest/download/manage-memory.ps1) en una carpeta propia y compara `Get-FileHash .\manage-memory.ps1 -Algorithm SHA256` con la huella de la [publicación estable](https://github.com/JairoQuispe/cdx-mem/releases/latest) antes de ejecutarlo. Conserva una copia de seguridad de tu base con los clientes cerrados. En PowerShell 7.3 o posterior, desde esa carpeta, usa el perfil de la instalación existente.

```powershell
pwsh -NoProfile -File .\manage-memory.ps1 -Action CheckUpdate -Json
pwsh -NoProfile -File .\manage-memory.ps1 -Action UpdateRemote -Json
pwsh -NoProfile -File .\manage-memory.ps1 -Action Status -Json
```

Si usas rutas personalizadas, conserva `-CodexHome`, `-DatabasePath`, `-CodexExe` y `-Project` en las tres órdenes. El gestor remoto identifica `cdx-mem@alias-local` mediante la CLI nativa de Codex. Requiere una instalación existente y respeta la desactivación del plugin. Para instalarlo por primera vez usa el ZIP completo y la acción `Install` descrita más abajo.

Desde la versión 0.11.3 puedes pedir estas acciones a Codex en el equipo de destino.

| Skill | Resultado |
|---|---|
| `$cdx-mem:memory-check-updates` | Compara `installedVersion` y `latestVersion`. Consulta metadatos sin descargar el ZIP. |
| `$cdx-mem:memory-update-plugin` | Aplica solo una versión estable superior. Si ya estás al día, devuelve `updated: false`. |

Si el gestor devuelve `previous_clients_active` y `resumeCommand`, copia ese comando antes de cerrar el chat. Cierra Codex y los clientes anteriores y ejecútalo en PowerShell 7. Aprovecha el paquete preparado sin repetir la descarga. Una actualización termina cuando el gestor confirma `ok: true` con la versión esperada. Vuelve a abrir Codex, revisa los hooks y empieza una conversación nueva.

Estas acciones consultan la [última publicación estable](https://docs.github.com/en/rest/releases/releases#get-the-latest-release) de `JairoQuispe/cdx-mem`. El gestor verifica el SHA-256 del ZIP publicado por GitHub antes de extraerlo. El origen del marketplace queda bajo `CODEX_HOME/memory/cdx-mem/updates/`. Conserva la carpeta en uso. Si la consulta falla o la huella no coincide, revisa la conexión o el paquete. No ejecutes un archivo rechazado.

Desde 0.11.2, el plugin incorpora un límite de reintentos a las indicaciones de `memory_code`. Mientras se actualiza el índice, Codex puede comprobar el estado una vez y repetir la consulta original si recibe `ready`. La actualización desde 0.11.1 conserva el esquema de memoria 6.

## Si Defender quitó la versión 0.11.0

Las capturas de `Behavior:Win32/Execution.A!ml` señalan `cdx-mem.exe` en la caché de Codex y en el runtime externo `0.11.0-2822ec546c5e9383`. El observador está integrado en ese ejecutable. [Microsoft identifica esta detección](https://www.microsoft.com/en-us/wdsi/threats/malware-encyclopedia-description?Name=Behavior%3AWin32%2FExecution.A%21ml) sin detallar la operación que la produjo. Los identificadores de proceso y la ruta por sí solos no permiten confirmar un falso positivo.

1. Cierra Codex y los clientes anteriores. En **Seguridad de Windows → Protección contra virus y amenazas → Amenazas permitidas**, si permitiste esta detección, selecciona **No permitir**. [Microsoft explica cómo retirar el permiso](https://support.microsoft.com/es-es/windows/security/threat-malware-protection/virus-and-threat-protection-in-the-windows-security-app). Mantén la protección en tiempo real, actualiza las definiciones y realiza un examen completo.
2. Conserva el historial y la base de memoria. Evita restaurar el archivo bloqueado, excluir carpetas o copiar binarios manualmente. Si la detección se repite, detén la instalación y anota nombre, hora, ruta y versión de Defender. El desarrollador puede solicitar una [revisión de Microsoft](https://www.microsoft.com/en-us/wdsi/filesubmission) con el artefacto que se distribuyó. Nunca adjuntes el perfil de Codex, credenciales, bases ni conversaciones.
3. Verifica la procedencia y el SHA256 del paquete nuevo antes de ejecutarlo. La suma identifica los bytes del paquete, sin acreditar al editor. Esta compilación local carece de firma Authenticode. Respeta las políticas de firma y ejecución de tu organización.

## Instalar o actualizar

Requisitos del paquete compilado en Windows 10/11 x64

- Codex con plugins, MCP y hooks. El gestor utiliza un `codex.exe` nativo. Si no está en PATH, indica su ruta con `-CodexExe`.
- PowerShell 7.3 o posterior para el gestor, Node.js 22 o posterior para la instalación, MCP y hooks, y Git para los proyectos con ramas e índice.
- [Visual C++ Redistributable x64](https://learn.microsoft.com/en-us/cpp/windows/latest-supported-vc-redist) compatible con el binario MSVC. El launcher opcional de la CLI usa Windows PowerShell 5.1.

Desde PowerShell 7, compara el resultado de `Get-FileHash .\cdx-mem-0.11.5-windows-x64.zip -Algorithm SHA256` con el valor recibido por un canal de confianza. Si coincide, extrae el ZIP completo en una carpeta estable. Conserva la carpeta anterior separada y realiza una copia de seguridad de la base con sus clientes cerrados antes de actualizar. Si trabajas desde las fuentes, ejecuta primero `.\build.ps1`. Desde la carpeta que contiene `manage-memory.ps1` y `.agents`, ajusta el proyecto y conserva el mismo perfil y base que en la instalación anterior.

```powershell
$proyecto = 'C:\Proyectos\MiProyecto'
$opciones = @{ MarketplaceRoot = "$PWD"; Project = $proyecto; Json = $true }
.\manage-memory.ps1 -Action Status @opciones
```

Para una instalación existente, incluso si perdió un ejecutable, usa `.\manage-memory.ps1 -Action Update @opciones`. Si el plugin nunca llegó a instalarse o el gestor indica `installed_plugin_required`, usa `.\manage-memory.ps1 -Action Install @opciones`. Esta última acción habilita explícitamente el plugin. El perfil se obtiene de `CODEX_HOME` o de `%USERPROFILE%\.codex`. Para ubicaciones personalizadas añade `CodexHome` o `DatabasePath` a las opciones.

Repite `Status`. Comprueba `ok`, `installed` y `enabled` en verdadero, y `lifecycle.runtime_version` en `0.11.5`. Revisa los hooks en Codex y abre una conversación nueva. Si aparece `previous_clients_active`, revisa `lifecycle.legacy_clients` con `Status` y cierra las sesiones anteriores. Si hay `rollbackFailed`, conserva el diagnóstico y la copia de seguridad y revisa el estado de mantenimiento antes de continuar.

| Resultado del gestor | Qué comprobar |
|---|---|
| `package_runtime_missing` | Falta el ejecutable en el origen de instalación. |
| `cached_runtime_missing` | Falta en la caché del plugin. |
| `external_runtime_missing` | Falta la copia de ejecución bajo `memory/cdx-mem/runtimes`. |
| `*_runtime_hash_mismatch` | La copia correspondiente tiene un SHA256 distinto. |
| `antivirus_blocked` | Windows informó al gestor de un bloqueo de antivirus al iniciar un proceso. |

El gestor se detiene al primer error. Un archivo ausente puede tener varias causas. Comprueba el [historial de protección](https://support.microsoft.com/en-us/windows/security/windows-security/protection-history-in-the-windows-security-app) para confirmar una intervención de Defender.

## Verificar el observador

El observador es opcional. Su proveedor exige **Codex CLI 0.174.0 o posterior** y autenticación válida. Si tienes varias versiones, configura `CDX_MEM_CODEX_EXE` con la ruta absoluta del `codex.exe` elegido en el entorno donde se inician la CLI y Codex. Repite `observer certify` tras actualizar o cambiar ese ejecutable. Cada versión debe superar las pruebas de aislamiento.

`unsupported_app_server_version` indica que la versión anunciada es anterior al mínimo o tiene un formato inesperado. Si aparece `app_server_version_mismatch`, comprueba que ambas fases del arranque utilizan la misma versión de Codex.

```powershell
$estado = .\manage-memory.ps1 -Action Status @opciones | ConvertFrom-Json
if (-not ($estado.ok -and $estado.installed -and $estado.enabled)) { throw 'Revisa la instalación.' }
$launcher = Join-Path $estado.installedPath 'bin/cdx-mem.cjs'
node.exe $launcher --db $estado.dbPath --project $proyecto observer certify
if ($LASTEXITCODE -ne 0) { throw 'Falló la certificación. Revisa el motivo antes de continuar.' }
node.exe $launcher --db $estado.dbPath --project $proyecto observer status
```

La certificación usa respuestas sintéticas locales. Si autorizas la extracción automática de eventos nuevos y el consumo de cuota del modelo, ejecuta `node.exe $launcher --db $estado.dbPath --project $proyecto observer enable`. Vuelve a comprobar `observer status` y `worker status`. Una pausa previa requiere revisar su causa antes de `observer resume`. La instalación por sí sola conserva la decisión del usuario.

## Cambios de Windows

- El worker de MCP hereda por defecto el grupo de procesos de Codex. Cuando Windows cierra ese grupo, también termina el worker. El siguiente evento admitido permite retomar el trabajo pendiente. El modo autónomo anterior requiere selección explícita.
- El observador crea el proceso de Codex dentro de un Job Object desde el inicio. Comprueba el certificado antes de habilitar o reanudar y mantiene la comprobación antes de cada solicitud.
- El gestor utiliza el launcher Node del plugin, respeta la política de PowerShell y verifica ambas copias del ejecutable antes de activar el paquete.
