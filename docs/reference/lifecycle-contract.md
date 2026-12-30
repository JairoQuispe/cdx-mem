# Ciclo de vida de cdx-mem 0.10.0

Contrato de la versión 0.10 con memoria schema 6 y contexto 2. El [contrato de código](codebase-contract.md) cubre el índice añadido en esta versión; los contratos de [ramas](branches-contract.md) y [grafo](graph-contract.md) conservan sus garantías. La validación actual se registra en el [informe de Codebase Intelligence](../testing/codebase-intelligence-0.10.0.md). Las evidencias históricas de fase 6 corresponden al ciclo de vida anterior 0.6; este documento no acredita pruebas por sí mismo.
Las pruebas propias del relay de Windows PowerShell 5.1 y del bootstrap Node verificaron 900.000 bytes
UTF-8, stderr, argumentos, código de salida, proyecto original y eliminación de
la caché mientras el proceso seguía abierto.

## Paquete y ejecución

`build.ps1` prepara memoria.
`build.ps1 -BinaryPath RUTA` empaqueta un ejecutable 0.10.0 ya compilado,
sin ejecutar Cargo. Sin esa opción lo compila. `-Test` ejecuta comprobaciones
adicionales; no acredita por adelantado sus resultados.

El paquete contiene `bin/cdx-mem.ps1`, `bin/cdx-mem.cjs`, metadatos en `bin/runtime.json` y
el ejecutable y el relay en `bin/runtime/0.10.0-<primeros16SHA256>/`:

```json
{
  "schema_version": 2,
  "version": "0.10.0",
  "sha256": "SHA256_COMPLETO_DE_64_HEXADECIMALES",
  "worker_protocol": 2,
  "memory_schema": 6,
  "context_schema": 2,
  "relay_abi": 1,
  "relay_file": "relay-<primeros16SHA256_DLL>.dll",
  "relay_sha256": "SHA256_COMPLETO_DE_LA_DLL",
  "relay_source_sha256": "SHA256_COMPLETO_DE_RELAY_CS"
}
```

El build compila `scripts/memory/relay.cs` con Windows PowerShell 5.1 para
.NET Framework y conserva una compilación por hash de fuente bajo
`target/memory-relay/`. El paquete incluye la fuente en `scripts/relay.cs`.
El arranque carga la DLL ya compilada; no invoca un compilador.

El launcher verifica los SHA completos y la vinculación versión/SHA del
ejecutable/SHA de la DLL incorporada en su código por el build. Publica una copia verificada en
`$CODEX_HOME/memory/cdx-mem/runtimes/0.7.0-<sha16>/cdx-mem.exe`.
La DLL `relay-<sha16>.dll` se publica en ese mismo directorio externo.
Un directorio existente con otro contenido causa error; no se sobrescribe.
Los runtimes anteriores se conservan fuera de la caché de Codex. No hay descarga
de modelos ni dependencias semánticas desde hooks.

MCP arranca `node.exe .\\bin\\cdx-mem.cjs serve --require-codex-project`;
los hooks de tipo command ejecutan ese mismo bootstrap con `hook`.
Ambos requieren Node.js 22 o posterior. El bootstrap usa solo módulos incluidos en Node,
sin npm ni red. Verifica los mismos metadatos y huellas, cierra los archivos del
paquete y cambia su directorio al runtime externo antes de iniciar Rust con
stdio heredado. No deja una imagen ejecutable ni un directorio abierto en la
caché. Se mantiene `required:false` y no se cambia la gracia global de Codex.

La CLI y la publicación del gestor conservan el launcher PowerShell. Este cambia la ubicación de
PowerShell y el directorio Win32 al runtime externo. Ambos launchers verifican
primero la copia externa existente y solo leen/copían el payload del paquete
al publicarlo; el destino vuelve a comprobarse antes de ejecutar. Conservan el
proyecto original mediante `--project`; los hooks verifican el `cwd` de su
evento y MCP exige el proyecto de los metadatos del host.

El transporte usa streams binarios con flush y EOF explícitos. Para CLI y entrada
por tubería se recomienda `powershell.exe -NoProfile -File RUTA_LAUNCHER ...`.
El launcher de CLI requiere Windows PowerShell 5.1; MCP y hooks requieren Node.js
22 o posterior, y build y gestión requieren PowerShell 7.3.
El gestor conserva soporte para los paquetes schema 1 archivados con su propio
launcher; no reescribe sus metadatos ni los presenta como schema 2.

## Gestión asistida

```powershell
.\manage-memory.ps1 -Action Install -CodexHome RUTA_PERFIL -MarketplaceRoot RUTA_REPO -Project RUTA_PROYECTO -Json
.\manage-memory.ps1 -Action Status -CodexHome RUTA_PERFIL -Project RUTA_PROYECTO -Json
.\manage-memory.ps1 -Action Update -CodexHome RUTA_PERFIL -MarketplaceRoot RUTA_NUEVO_PAQUETE -Project RUTA_PROYECTO -Json
.\manage-memory.ps1 -Action Uninstall -CodexHome RUTA_PERFIL -Project RUTA_PROYECTO -Json
```

`-CodexExe` selecciona un `codex.exe` nativo; `-DatabasePath`, una base personalizada.
Se mantiene `cdx-mem@alias-local`, sin crear otra copia de hooks. Los
fixtures pueden usar otro marketplace declarado en su catálogo. La respuesta
nativa `plugin add --json` proporciona el `installedPath` real; no se deduce la
caché a partir de una versión documentada.

El gestor guarda metadatos propios y copias del paquete bajo
`memory/cdx-mem/management/`; no copia autenticación ni el config global.
`Update` rechaza un plugin nativamente deshabilitado antes de mantener, cambiar
configuración o reemplazar caché. `Install` es una activación explícita.
Solo `Install` y `Update` exigen Node 22+ durante el preflight. `Status`,
`Uninstall` y `Purge` usan el runtime Rust verificado directamente y pueden
administrar o retirar el paquete aunque Node ya no esté instalado.
Ninguna acción concede confianza a hooks automáticamente.

Un cambio de carpeta de origen requiere retirar y registrar de nuevo ese
marketplace en Codex 0.174. El gestor lo rechaza antes de mantener o cambiar
caché/config si existe cualquier otro plugin instalado en ese marketplace.
Actualizar el paquete en la misma carpeta de origen sigue siendo el flujo normal.

La actualización valida el candidato, pide mantenimiento durable, verifica la
salida del worker, instala y comprueba el paquete, y activa con el token de
mantenimiento. El flag previo del worker se restaura al activar; no se activa
el observador ni se reintenta inferencia pausada.

Si falla antes de activar, se intenta restaurar caché y marketplace previos.
Solo se reanuda cuando los inventarios completos de rutas relativas y SHA256
de la fuente anterior y su copia guardada coinciden, y el
estado puede restaurarse sin sorpresa. Si esa fuente fue sobrescrita,
desapareció o el rollback no se pudo comprobar, permanece el mantenimiento y
se informa `rollbackFailed`, `backupPath` y `maintenanceToken`. Una activación
de resultado desconocido tampoco se revierte a ciegas.

`Uninstall` asistido detiene y deshabilita el servicio antes del retiro nativo,
conservando base y runtimes. `worker stop` no sustituye esta operación: no
bloquea todas las mutaciones de MCP y hooks.

## Generaciones, migración y purga

La compatibilidad declarada es worker 2, memoria 6, contexto 2 y lifecycle 1.
Mantenimiento y activación cambian generaciones. Una conexión MCP vieja debe
reconectarse; no sigue vigente por tener un proceso vivo. Antes de actualizar
desde 0.5 hay que cerrar sus conversaciones/MCP: esa versión no conoce el gate
nuevo. Un propietario legacy o desconocido no se mata ni se trata como una
parada verificada.

`lifecycle status` devuelve `{"lifecycle": DTO, "project": {"id": ID, "root": RUTA}}`.
`prepare-update` devuelve token opaco, generación, flag previo del worker y
`worker_stopped`; `activate --token TOKEN` comprueba esa autorización local.
Los tokens de mantenimiento no son argumentos de herramientas del modelo.

```powershell
.\manage-memory.ps1 -Action Status -CodexHome RUTA_PERFIL -DatabasePath RUTA_DB -Project RUTA_A -Json
.\manage-memory.ps1 -Action Purge -CodexHome RUTA_PERFIL -DatabasePath RUTA_DB -Project RUTA_A -ConfirmProjectId ID_VERIFICADO_DE_A -Json
powershell.exe -NoProfile -File .\plugins\cdx-mem\bin\cdx-mem.ps1 --db RUTA_DB --project RUTA_A lifecycle reenable-project --confirm-project-id ID_VERIFICADO_DE_A
```

La purga requiere directorio y confirmación exacta del identificador de ámbito.
Elimina material de A y conserva B en la misma base. Mantiene una cerca de
generación y atribución que impide recrear lo borrado desde actores anteriores;
el proyecto queda bloqueado hasta una rehabilitación explícita.
`reenable-project` crea una generación nueva: no vuelve vigentes los MCP ni
actores antiguos y no reproduce backlog pagado. Deben abrirse sesiones nuevas.
La base no se borra como archivo ni se recorre el árbol del proyecto.

`physical_cleanup_pending` distingue exclusión/borrado lógico de recuperación
física de páginas SQLite, WAL, lectores o copias externas. No se promete borrar
contenido ya entregado a Codex, su historial, backups ajenos ni archivos del
usuario. `memory_forget` sigue siendo la operación de un recuerdo concreto.

## Retiro directo y escritorio

El retiro nativo `codex plugin remove cdx-mem@alias-local` no ejecuta
`lifecycle uninstall`. Tras retirar y cerrar sesiones, los leases duran 15
segundos y el worker sale después de 60 segundos sin clientes ni trabajo válido.
El fixture previsto comprueba un máximo de 90 segundos en esas condiciones;
no es un plazo universal para cualquier trabajo en curso.

Los hooks necesitan revisión en `/hooks` o Settings → Hooks. Un payload nuevo
modifica el script vinculado al SHA y requiere revisar el paquete actual.
El usuario confirmó la revisión de hooks y el reinicio de la aplicación. La
[prueba propia de escritorio](../../target/memory-phase6/desktop-injection-final/result.json)
acredita índice al inicio y detalle para una petición humana. No se automatizó
la UI ni se ejecutó compactación en esa superficie; su evidencia de CLI se
conserva por separado.

La [validación manual de 0.8.0](../testing/lifecycle-and-gui.md) añade lectura
entre sesiones, corrección y reinyección tras compactación desde la GUI sobre
el candidato actual. El informe distingue las comprobaciones pendientes y
mantiene las evidencias anteriores como históricas.

Fuentes: [CLI 0.174](https://github.com/openai/codex/blob/rust-v0.174.0/codex-rs/cli/src/plugin_cmd.rs),
[caché y reemplazo nativo](https://github.com/openai/codex/blob/rust-v0.174.0/codex-rs/core-plugins/src/store.rs),
[paquetes](https://developers.openai.com/plugins/build/plugins) y
[confianza de hooks](https://learn.chatgpt.com/docs/hooks#review-and-trust-hooks).

## Compatibilidad de 0.9.0 y 0.10.0

Memory Branches eleva memoria a schema 5 y contexto a 2. La actualización asistida conserva los recuerdos previos como compartidos y mantiene IDs, FTS y grafo. Los clientes anteriores deben cerrarse antes de migrar. La compatibilidad con memoria 3/4 y contexto 1 en los launchers permite gestionar paquetes anteriores durante la actualización.

Codebase Intelligence eleva memoria a schema 6 sin cambiar contexto 2, worker 2 ni relay ABI 1. El gestor y los launchers admiten memoria 3, 4, 5 y 6 para administrar la transición. La migración conserva los recuerdos y relaciones; el índice de código se reconstruye con el nuevo runtime. Actualizar el paquete no cierra por sí solo los servidores MCP de versiones anteriores.

Los nueve handlers del paquete 0.10 se reparten entre cuatro receptores MCP y cinco comandos. En Windows, el arranque desde MCP usa una tarea temporal del usuario con privilegios mínimos, que se retira al comenzar. Los comandos solicitan breakaway únicamente donde el Job del host lo permite. Ambos caminos conservan los controles de generación, identidad y parada descritos en el [contrato de código](codebase-contract.md). Los hooks modificados requieren la revisión nativa de confianza al actualizar el paquete real. Las pruebas con perfiles temporales no conceden esa confianza al perfil del usuario.
