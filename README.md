# cdx-mem 0.11.5 para Codex en Windows

**Hotfix de disponibilidad de memory_code.** Las revisiones sin cambios conservan el índice publicado. Si una consulta coincide con una actualización, contexto e impacto esperan un segundo y repiten la lectura una vez. Una indexación real más larga puede seguir devolviendo queued o updating. Se conserva el esquema de memoria 6.

**Actualizaciones desde [GitHub Releases](https://github.com/JairoQuispe/cdx-mem/releases/latest).** En el equipo que quieres actualizar, usa `$cdx-mem:memory-check-updates` para comparar versiones o `$cdx-mem:memory-update-plugin` para descargar, verificar y aplicar el ZIP de Windows x64. Ambas acciones se ejecutan a petición. Los hooks y el servidor MCP siguen funcionando sin consultar GitHub.

**Para llevar la versión 0.11.5 a otro equipo**, copia el [ZIP de Windows x64](https://github.com/JairoQuispe/cdx-mem/releases/download/v0.11.5/cdx-mem-0.11.5-windows-x64.zip) y su [archivo SHA-256](https://github.com/JairoQuispe/cdx-mem/releases/download/v0.11.5/cdx-mem-0.11.5-windows-x64.zip.sha256). Comprueba su integridad en PowerShell desde la carpeta de destino.

```powershell
$zip = '.\cdx-mem-0.11.5-windows-x64.zip'
$sha256 = ((Get-Content -LiteralPath ($zip + '.sha256') -Raw -ErrorAction Stop).Trim() -split '\s+')[0]
if ((Get-FileHash -LiteralPath $zip -Algorithm SHA256 -ErrorAction Stop).Hash -ne $sha256) {
    throw 'El ZIP no coincide con la publicación. Descárgalo de nuevo.'
}
```

Si la comprobación termina sin errores, extrae el ZIP completo en una carpeta permanente. Cierra Codex y sigue la sección «Instalar o actualizar» de `INSTALAR.md`. Usa `Update` para una instalación existente o `Install` para una nueva.

**Si tienes 0.11.2 o anterior**, descarga [manage-memory.ps1](https://github.com/JairoQuispe/cdx-mem/releases/latest/download/manage-memory.ps1) y verifica su SHA-256 con la publicación. Cierra Codex y ejecuta desde la carpeta de descarga en PowerShell 7.3 o posterior.

```powershell
pwsh -NoProfile -File .\manage-memory.ps1 -Action CheckUpdate -Json
pwsh -NoProfile -File .\manage-memory.ps1 -Action UpdateRemote -Json
```

Si hay clientes activos, el gestor devuelve `previous_clients_active` y el comando `resumeCommand` para terminar con el paquete ya preparado. Conserva la carpeta de actualización y revisa los hooks al abrir Codex. Consulta la [guía para perfiles personalizados e instalaciones nuevas](docs/reference/windows-defender.md).

**Novedad en 0.11.2.** Si el índice de código está pendiente, `memory_code` indica a Codex cuándo reintentar la consulta y cuándo seguir con los archivos. La actualización desde 0.11.1 conserva el esquema de memoria 6.

**Actualización para Windows.** Desde 0.11.1 el worker que arranca MCP queda bajo el control del host. El gestor verifica las dos copias del ejecutable y el observador comprueba el certificado antes de activar la extracción. Si Windows quitó `cdx-mem.exe`, consulta [cómo verificar y actualizar el paquete](docs/reference/windows-defender.md).

El paquete y el ejecutable se llaman `cdx-mem`. El identificador de instalación es `cdx-mem@alias-local`, el servidor MCP es `cdx_mem` y las variables propias usan el prefijo `CDX_MEM_`. La skill se invoca como `$cdx-mem:memory-checkpoint` o con la forma corta `$memory-checkpoint`.

La memoria existente conserva sus identificadores y sus relaciones. Se aceptan las variables anteriores `CODEX_MEMORY_*` como alias cuando no está definida su equivalente nueva. Si falta la base nueva bajo `memory/cdx-mem/`, se usa la base anterior bajo `memory/codex-memory/`. Las bases personalizadas se seleccionan con `-DatabasePath` o `CDX_MEM_DB`. El cambio de identidad del plugin requiere instalar `cdx-mem@alias-local` y retirar la instalación anterior conservando esa misma base.

Memoria local persistente por proyecto con SQLite, FTS5, corrección y olvido. El acceso progresivo ofrece un índice breve, contexto cronológico y detalle elegido por MCP. El runtime versionado y la gestión asistida se describen en el [contrato de ciclo de vida](docs/reference/lifecycle-contract.md) y su [plan histórico](docs/history/plan-memoria-persistente.md). Sus pruebas integradas se documentan por separado: no se considera validación de escritorio por haber pasado CLI. Se conservan el [alcance de fase 5](docs/history/fase5-memoria.md), el [observador de fase 4](docs/history/fase4-memoria.md), el [hito manual](docs/history/fase1-memoria.md), la [captura de fase 2](docs/history/fase2-memoria.md) y el [MCP de fase 3](docs/history/fase3-memoria.md).

## Estructura del proyecto

| Ruta | Contenido |
|---|---|
| `src/main.rs`, `src/mcp.rs`, `src/memory/` | CLI, transporte MCP y lógica de memoria. |
| `plugins/cdx-mem/` | Manifiesto, hooks y skills del paquete distribuible. |
| `scripts/memory/` | Fuentes de los launchers y del relay usados por `build.ps1`. |
| `scripts/dev/`, `scripts/benchmarks/` | Herramientas de desarrollo y experimentos. |
| `tests/`, `tests/fixtures/` | Pruebas de integración y datos compartidos con las pruebas Rust. |
| `examples/` | Auxiliar de medición de tokens, fuera del paquete. |
| [docs](docs/README.md) | Guía técnica, contratos vigentes e historial de validaciones. |
| `target/` | Compilación, runtimes de desarrollo y evidencias locales. |

`build.ps1` compila y prepara el plugin local. Genera `plugins/cdx-mem/bin/` y copia el gestor y el relay a `plugins/cdx-mem/scripts/`. Esas salidas están excluidas de Git. Edita sus fuentes en la raíz y en `scripts/memory/`. `.codex/config.toml` contiene rutas de esta máquina y se regenera con `scripts/dev/setup-context-mode.ps1`.

Para preparar una publicación de Windows x64, confirma los cambios en Git, ejecuta `.\build.ps1` y después `py -3 -B scripts/memory/package-release.py`. Este último genera el ZIP y su archivo `.sha256` en `target/packages/`. En GitHub Releases crea un borrador para ese commit con la etiqueta `vX.Y.Z`, adjunta ambos archivos y el `manage-memory.ps1` de la raíz. Incluye las huellas del gestor y del ZIP en las notas. Publica como última versión estable solo después de verificar los adjuntos. Subir código a `main` por sí solo no distribuye actualizaciones.

## Codebase Intelligence por CLI, MCP y contexto automático

**La versión 0.11.0 amplía el índice a proyectos Odoo y de escritorio, con filtros por proyecto.** Las [notas de versión y validación](docs/testing/release-0.11.0.md) describen los formatos, la actualización y las comprobaciones del paquete.

La versión base 0.10.0 pasó los criterios de entrega en Windows. La recuperación alcanzó el 90 % por idioma, sin rutas prohibidas. En veinte sesiones, los hooks midieron p95 de 324 / 173 / 155 ms para inicio, consulta y reinyección. Pasaron la suite completa, la actualización desde 0.9 y la purga en perfiles temporales. El [cierre de la Fase 6](docs/testing/codebase-intelligence-fixes-0.10.0.md) recoge esa evidencia histórica y sus limitaciones. La [instalación real y validación en la app](docs/testing/host-installation-0.10.0.md) acreditan la reconexión posterior del MCP de esa versión.

0.11.0 permite construir y actualizar un índice local del árbol Git, seleccionar archivos por tarea y consultar el impacto de cambiar una función sin volver a analizar archivos en cada consulta. El parser Rust recoge declaraciones, módulos, imports y referencias con sus líneas. Python, XML de Odoo, TypeScript/TSX, JavaScript/JSX, HTML, CSS, JSON, PowerShell, Markdown, Java y C# tienen extracción estructural con Tree-sitter. Se guardan identificadores y relaciones estáticas; se omiten cuerpos y valores literales ajenos a esos identificadores. El índice de código y los recuerdos comparten SQLite con esquema 6.

`codebase.include_paths` y `codebase.exclude_paths` aceptan globs relativos al proyecto en `.codex/memory.json`. Las exclusiones tienen prioridad; una lista de inclusión vacía conserva todos los archivos admitidos. Para Odoo, el [ejemplo](docs/reference/codebase.odoo.config.example.json) limita el índice a Python y XML de `custom_addons`, excluyendo `odoo-src`. El [ejemplo de escritorio](docs/reference/codebase.desktop.config.example.json) selecciona TypeScript, JavaScript, HTML, CSS, JSON, scripts/módulos PowerShell, Markdown, Java, C# y proyectos MSBuild en todo el proyecto. Fusiona el bloque `codebase` con la configuración existente. Estos filtros no cambian la captura de eventos. El [contrato](docs/reference/codebase-contract.md#lenguajes-y-relaciones-estáticas) describe el alcance del análisis.

La [validación de los lenguajes y filtros](docs/testing/codebase-languages-0.10.0.md) registra pruebas de CLI/MCP, incrementalidad y compatibilidad Rust del ejecutable ampliado. Los resultados históricos de escala y recuperación del candidato base no acreditan esos mismos resultados para los lenguajes nuevos.

La [ampliación de formatos](docs/testing/codebase-extra-formats-0.10.0.md) verifica además JSON, scripts y módulos PowerShell, Markdown, Java y proyectos C#, con reconstrucción de la caché anterior.

```powershell
& .\target\release\cdx-mem.exe --project . code index
& .\target\release\cdx-mem.exe --project . code status
& .\target\release\cdx-mem.exe --project . code context latest_pending
& .\target\release\cdx-mem.exe --project . code context "¿Dónde se priorizan los pendientes al abrir un chat?"
& .\target\release\cdx-mem.exe --project . code impact src/memory/retrieval.rs --symbol latest_pending --depth 2
```

El impacto devuelve llamadores y caminos de hasta dos saltos, separa imports y referencias por nombre y expone los destinos inciertos. Sugiere pruebas por proximidad, sin demostrar cobertura. El [contrato](docs/reference/codebase-contract.md) explica los límites y la resolución conservadora.

`code context` combina coincidencias exactas, FTS5 sobre nombres y rutas y archivos asociados por decisiones o soluciones vigentes de la rama o compartidas. Devuelve hasta 10 rutas distintas por defecto, con máximo 15, y explica las coincidencias y referencias a recuerdos. Corregir u olvidar un recuerdo retira esa asociación en la siguiente consulta, sin reindexar. Si no hay evidencia suficiente, devuelve resultados vacíos.

Codex accede a las mismas consultas mediante `memory_code`, con acciones `context`, `impact` y `status`. El proyecto procede del host. Para leer los cuerpos, abre los archivos en los rangos indicados; las sugerencias de código no se guardan como recuerdos.

Si el índice está en cola o actualizándose, las listas vacías aún no permiten sacar conclusiones. El [aviso `retry_hint`](docs/reference/codebase-contract.md#mcp-y-validación-compartida) indica a Codex que siga trabajando con los archivos, compruebe `status` una sola vez y repita la consulta original solo si recibe `ready`. Si sigue pendiente, el aviso marca cero reintentos.

El primer `SessionStart` admitido en un repositorio Git encola la actualización en el worker, sin recorrer ni analizar el árbol dentro del hook. Las solicitudes del mismo proyecto se agrupan. Las ediciones aportan pistas de rutas y una reconciliación periódica con Git detecta también cambios externos, preparados y sin seguimiento. El worker compara metadatos y huellas antes de analizar: los archivos intactos reutilizan sus hechos sintácticos. `code index` sigue disponible como reconciliación explícita.

El índice pertenece al proyecto y worktree verificados. Cambiar de rama, commit o exclusiones invalida su vista hasta terminar una reconciliación compatible; las consultas no entregan una publicación parcial. `code status` muestra fase, revisión, progreso y los últimos recuentos de archivos leídos, analizados y omitidos. `worker stop` y mantenimiento detienen la publicación; un reinicio reanuda trabajo válido. La purga elimina solicitudes y cachés del proyecto. Los automatismos respetan los controles de captura y contexto, `codebase.enabled` y el aislamiento del observador. El catálogo MCP conserva diez herramientas públicas y dos receptores internos.

Actualiza con los clientes anteriores cerrados. La migración conserva recuerdos, revisiones y relaciones y requiere las comprobaciones de compatibilidad del gestor. Compilar el paquete no modifica la instalación activa.

`UserPromptSubmit` puede aportar hasta tres pistas de código de alta confianza desde el índice listo, con ruta, símbolo cuando está respaldado y motivo. Comparten el presupuesto con los recuerdos, que conservan prioridad; las consultas débiles o un índice ocupado, atrasado o incompleto omiten las pistas. No se reinyectan al compactar o reanudar. Se activa por defecto en repositorios Git y se desactiva con `{"codebase":{"enabled":false}}` en `.codex/memory.json`, deteniendo también la indexación. Consulta el [contrato](docs/reference/context-contract.md#pistas-de-código-en-0100).

## Memory Branches en 0.9.0

Los recuerdos nuevos pertenecen a la rama Git activa. Las búsquedas, el grafo, el índice inicial y la reinyección combinan esa rama con los recuerdos compartidos del proyecto. El cambio de rama se detecta también en una conexión MCP abierta. Los recuerdos anteriores a 0.9 se conservan como compartidos, con sus IDs y relaciones.

Usa `memory_save` con `"scope":"project"` para guardar convenciones globales. Omitir `scope` guarda en la rama actual. `memory_update` conserva el ámbito del recuerdo. Los resultados muestran `branch`, con `null` para el ámbito compartido.

Después de verificar que una funcionalidad está integrada, comparte los recuerdos elegidos con `memory_branches`, `{"action":"promote","id":"mem_ID"}`. La promoción es explícita, crea una revisión y conserva procedencia e historial. Promueve primero las dependencias que también sean específicas de la rama.

Al volver a consultar, guardar o recibir contexto, se detectan las ramas locales eliminadas y se archivan sus recuerdos. El historial sigue disponible con `memory_branches`, `{"action":"history","branch":"feature/postgresql"}`. Usa `{"action":"get","id":"mem_ID"}` para leer una versión archivada. Recrear el mismo nombre empieza con recuerdos nuevos. El olvido sigue eliminando el contenido de toda la cadena.

```powershell
& .\target\release\cdx-mem.exe --project . branches status
& .\target\release\cdx-mem.exe --project . branches promote mem_ID
& .\target\release\cdx-mem.exe --project . branches history feature/postgresql
& .\target\release\cdx-mem.exe --project . branches get mem_ID
```

Git debe estar disponible en PATH. Un HEAD separado usa un ámbito por commit. Los directorios sin Git usan memoria compartida y los worktrees conservan su aislamiento por proyecto. La migración transaccional pasa a memoria schema 5 y contexto 2. Cierra los clientes anteriores antes de actualizar. [Contrato y límites de Memory Branches](docs/reference/branches-contract.md).

## Retomar el trabajo con Memory Checkpoint

Al terminar una sesión, escribe el siguiente mensaje al principio de un turno.

> `$memory-checkpoint Guarda el progreso para continuar mañana.`

La [skill](plugins/cdx-mem/skills/memory-checkpoint/SKILL.md) usa el agente actual y las herramientas MCP del proyecto. Consolida decisiones confirmadas, problemas resueltos con su causa y verificación, restricciones, archivos modificados y tareas pendientes. Busca antecedentes en el grafo, reutiliza recuerdos sin cambios y actualiza los que hayan cambiado, conservando la procedencia. No requiere activar el observador.

En otra conversación del mismo proyecto, pregunta «¿Dónde lo dejamos?». El índice inicial reserva el primer título para el pendiente vigente actualizado más recientemente que sea visible y quepa en el presupuesto. Los demás títulos siguen el orden habitual. Codex puede consultar el detalle con `memory_get` y los antecedentes con `memory_related`. Cuando el trabajo se resuelva, vuelve a pedir un checkpoint para que el pendiente pase a ser un resultado verificado.

Para usar la forma corta, escribe el comando como primera palabra y mantén activos los hooks, la captura y el contexto automático. Si has desactivado alguno de ellos o reducido el presupuesto de contexto, invoca `$cdx-mem:memory-checkpoint` directamente. Sin índice automático, pide a Codex que busque los pendientes del proyecto por MCP.

## Memoria híbrida: FTS5 y grafo

La versión 0.7 conserva FTS5 y añade un grafo de recuerdos, archivos y conceptos en la misma base SQLite. `memory_save` y `memory_update` aceptan `concepts` y `relations`; los archivos de `files` se indexan automáticamente. Las relaciones explícitas pueden ser `depends_on` o `related_to`, siempre con un recuerdo vigente del mismo proyecto.

`memory_search` conserva el índice léxico en `memories` y añade vecinos explicados en `related`. La nueva herramienta `memory_related` consulta por `id`, `file` o `concept`, con uno o dos pasos. Cada conexión devuelve su camino. Los filtros y el aislamiento por proyecto se conservan. La corrección sigue versiones y el olvido retira conexiones y etiquetas huérfanas.

El grafo no activa modelos ni infiere conceptos: se declaran al guardar; el observador actual aporta los archivos que ya captura. Los hooks mantienen su selección léxica y sus límites. La búsqueda explícita es híbrida. [Contrato, ejemplos y límites](docs/reference/graph-contract.md).

El esquema de memoria pasa de 3 a 4 mediante migración transaccional con backfill de archivos existentes. Actualiza mediante el gestor asistido y reconecta las conversaciones. La comparación experimental anterior se conserva [por separado](docs/history/fts5-graph-comparison.md); sus cifras no son mediciones de esta implementación.

## Contexto automático

La [validación de fase 7](docs/history/fase7-memoria.md) registra 206 pruebas Rust, nueve grupos de instalación/actualización/retirada en cada backend y una petición real desde el compositor de escritorio con respuesta correcta sin herramientas. El candidato local `0.6.0`, core `da26269e`, cumple los 750 ms p95 para los handlers de inicio, inyección y reinyección en los escenarios nativos medidos; los demás hooks y el arranque completo se documentan aparte. La evaluación conserva sus costes desconocidos y no acredita ahorro.

Al instalar el paquete, los hooks aportan títulos al iniciar y detalles relevantes para la petición. La compactación y la reapertura revalidan los detalles ya seleccionados. El máximo predeterminado es cinco recuerdos y 1.200 tokens aproximados por bloque, incluyendo procedencia; el índice usa hasta 300. Los hooks no llaman a un modelo. La reinyección tras compactación cuenta con evidencia de CLI y de una [prueba manual de GUI en 0.8.0](docs/testing/lifecycle-and-gui.md), que entregó la revisión vigente antes de la siguiente pregunta.

Se desactiva con `{"context":{"enabled":false}}` en `.codex/memory.json` o `CDX_MEM_CONTEXT=0`; desactivar captura también evita estas entregas. `context status` muestra configuración y metadatos, y `retrieve CONSULTA` diagnostica la selección sin inyectar. [Ejemplo completo](docs/reference/context.config.example.json).

La recuperación es léxica. El conjunto independiente de diez paráfrasis positivas recuperó **0/10**: no acredita recuperación semántica. La búsqueda MCP explícita sigue disponible. El experimento local de embeddings mejoró candidatos, pero no logró una política de inyección con la precisión exigida; no es una dependencia del producto ni se descarga desde hooks. El olvido evita entregas futuras, pero no borra texto que un hilo ya recibió.

## Compilar e instalar la memoria

Para compilar y gestionar requiere Windows, PowerShell 7.3 o posterior y Rust/MSVC 1.101 o posterior; la CLI conserva Windows PowerShell 5.1. MCP y hooks requieren Node.js 22 o posterior y usan un bootstrap sin npm ni red. `Install` y `Update` verifican Node; `Status`, `Uninstall` y `Purge` funcionan sin Node mediante Rust directo. La CLI de referencia es Codex 0.174.0. Cierra las conversaciones/MCP de versiones anteriores antes de actualizar y abre sesiones nuevas después de migrar el esquema. El gestor verifica la parada del worker antes de reemplazar el paquete.

Por defecto MCP inicia el worker como hijo directo, sin tareas programadas. Si Windows cierra el grupo de procesos de Codex, el siguiente evento admitido permite retomar el trabajo pendiente. El modo autónomo anterior es opcional. Ver [contrato del worker](docs/reference/codebase-contract.md).

```powershell
.\build.ps1
.\manage-memory.ps1 -Action Install -CodexHome "$env:USERPROFILE\.codex" -MarketplaceRoot "$PWD" -Project "$PWD" -Json
codex plugin list --json
```

El gestor mantiene el identificador `cdx-mem@alias-local`. `Update` rechaza un plugin nativamente deshabilitado; `Install` es una activación explícita. Para actualizar usa el mismo comando con `-Action Update`; para retirar conservando datos, `-Action Uninstall`. `-CodexExe` selecciona un ejecutable nativo concreto y `-DatabasePath` una base personalizada. Abre una conversación nueva para reconectar MCP después de cambiar generaciones.

La caché contiene un launcher estable y el payload versionado. `bin/runtime.json` schema 2 vincula los SHA256 completos del ejecutable, el relay y su fuente. El build compila la DLL .NET Framework; el arranque la carga sin compilar. El ejecutable activo y `relay-<sha16>.dll` se copian, con SHA256 verificado, fuera de la caché a `$CODEX_HOME/memory/cdx-mem/runtimes/<version-sha16>/`. No se sobrescribe un runtime existente distinto. Las versiones declaradas son worker 2, memoria 6, contexto 2 y lifecycle 1. El gestor y los launchers conservan soporte de gestión para memoria 3, 4 y 5. Un rollback incompleto permanece en mantenimiento y devuelve sus rutas y token, sin reanudar a ciegas.

Pide a Codex guardar una decisión con `memory_save`; en otra conversación del mismo proyecto, recuperarla con `memory_search`. `memory_timeline` aporta contexto y `memory_get` lee los identificadores elegidos. También existen `memory_update`, `memory_forget` y `memory_status`.

Revisa los hooks en `/hooks` de la CLI o **Settings → Hooks** de la aplicación y abre una conversación nueva para cargar la versión instalada. La captura conserva prompts y respuestas visibles, resultados de herramientas, errores y eventos de sesión admitidos. Devuelve el control sin esperar inferencia. Sin activar el observador, los lotes quedan en `awaiting_provider` y puedes crear recuerdos con `memory_save`. La [validación de escritorio de 0.8.0](docs/testing/lifecycle-and-gui.md) distingue los casos manuales comprobados de los pendientes. La [prueba histórica de fase 7](target/memory-phase7/desktop-final-gui-da26269e/root-gui-verification.json) conserva una petición humana con detalle automático y respuesta correcta sin herramientas; su recuerdo temporal se retiró después. La evidencia anterior del índice al inicio se conserva en [fase 6](docs/history/fase6-memoria.md).

El observador está desactivado por defecto y requiere **Codex CLI 0.174.0 o posterior**. Ejecuta `observer certify` para comprobar el aislamiento con respuestas locales sintéticas. Repite la certificación si cambias el ejecutable de Codex. Consulta la [configuración y los comandos](docs/README.md) antes de activar la extracción automática de eventos nuevos con `observer enable`. Puedes detenerla con `observer disable`. Cuota, autenticación, aislamiento o consumo desconocido producen una pausa durable. Los tokens reservados no representan un límite duro de facturación.

El servidor del paquete exige el directorio de proyecto que Codex proporciona en los metadatos `codex/sandbox-state`. Nunca utiliza la carpeta de caché del plugin como sustituto. En Windows, la identidad del proyecto se basa en volumen e identificador de directorio: los worktrees y directorios distintos permanecen separados incluso con nombres que solo difieren en mayúsculas.

La búsqueda admite tipo, referencia de archivo e intervalo de creación. Las fechas son segundos Unix en `[since, until)`. La línea temporal devuelve índices y permite páginas por cursor; `memory_get` conserva la forma `id` y admite `ids` para uno a cinco recuerdos, todos vigentes en el proyecto. Ejemplos CLI desde la raíz:

```powershell
powershell.exe -NoProfile -File .\plugins\cdx-mem\bin\cdx-mem.ps1 search 'catálogo' --kind decision --file src/catalog.rs
powershell.exe -NoProfile -File .\plugins\cdx-mem\bin\cdx-mem.ps1 timeline --since 0 --limit 5
powershell.exe -NoProfile -File .\plugins\cdx-mem\bin\cdx-mem.ps1 timeline --anchor-id ID_DEL_RECUERDO
powershell.exe -NoProfile -File .\plugins\cdx-mem\bin\cdx-mem.ps1 get ID_DEL_RECUERDO
```

## Datos y comprobación

La CLI resuelve `--db`, `CDX_MEM_DB`, `PLUGIN_DATA/memory.sqlite3` y, como alternativa estable, `$CODEX_HOME/memory/cdx-mem/memory.sqlite3`. Si `CODEX_HOME` está ausente se utiliza `%USERPROFILE%/.codex`. El paquete vacía `PLUGIN_DATA` en sus propios procesos MCP y hooks para que ambos compartan esa ruta estable; `CDX_MEM_DB` permite elegir otra. Para inspeccionar por CLI una instalación personalizada, pasa `--db` explícitamente.

```powershell
powershell.exe -NoProfile -File .\plugins\cdx-mem\bin\cdx-mem.ps1 worker status
powershell.exe -NoProfile -File .\plugins\cdx-mem\bin\cdx-mem.ps1 capture status
powershell.exe -NoProfile -File .\plugins\cdx-mem\bin\cdx-mem.ps1 capture batches --limit 10
powershell.exe -NoProfile -File .\plugins\cdx-mem\bin\cdx-mem.ps1 worker stop
```

`worker stop` persiste la parada y evita arranques desde hooks; `worker start` la revierte. Detén el worker antes de reemplazar el ejecutable en Windows. Sale por inactividad tras 60 segundos sin clientes ni trabajo preparable. El contenido de eventos tiene retención de 24 horas; trabajos y lotes caducan en un máximo de cinco minutos y nunca después de sus fuentes.

Para actualizar o retirar el paquete usa el gestor asistido, que añade mantenimiento y verificación de procesos; `worker stop` por sí solo no bloquea todas las mutaciones de MCP. El retiro nativo directo no ejecuta esa operación. Tras retirar y cerrar sesiones, los leases de 15 segundos y la inactividad de 60 segundos permiten la salida cuando ya no queda trabajo válido; el fixture de fase 6 tiene un techo de 90 segundos para ese escenario, no una garantía global.

La purga es una operación distinta y explícita por proyecto: primero consulta `manage-memory.ps1 -Action Status -Project RUTA_A -Json` y revisa `project.id`; después usa `-Action Purge -Project RUTA_A -ConfirmProjectId ID_DE_A`. A y B se mantienen separados incluso dentro de la misma base. La purga deja una cerca contra actores anteriores y bloquea el ámbito hasta `lifecycle reenable-project --confirm-project-id ID_DE_A`, seguido de sesiones nuevas. `physical_cleanup_pending` informa de limpieza física pendiente de SQLite/WAL; no promete borrar historial de Codex ni copias externas. [Contrato completo](docs/reference/lifecycle-contract.md).

Para desactivar la captura de este proyecto crea `.codex/memory.json` con `{"capture":{"enabled":false}}`. También puedes definir `CDX_MEM_CAPTURE=0` antes de abrir Codex. [Ejemplo de exclusiones](docs/reference/capture.config.example.json). El filtrado de credenciales es heurístico: usa las exclusiones para rutas sensibles. `CDX_MEM_OBSERVER=1` excluye sesiones identificadas como observador. No se leen transcritos ni razonamiento privado.

```powershell
.\build.ps1 -Test
```

`-Test` requiere Python 3.11 o posterior con el launcher `py` y Codex CLI disponible en `PATH`. El script comprueba los códigos de salida de cada herramienta y detiene el empaquetado si falla la compilación.

Las pruebas normales usan procesos reales y un proveedor local simulado, sin cuota de modelos. Cubren protocolo, instalación, captura, subagentes, caídas y latencia por componentes. `tests/memory_e2e.py --live` es una comprobación separada que consume cuota de modelos; separa el control vacío, el guardado y la recuperación, sin incluir la respuesta en la segunda petición.

`context-mode` está instalado como herramienta de desarrollo del proyecto y registrado en `.codex/config.toml`. Se verificó su uso con Node 26.15.1. La instalación se puede regenerar con `scripts/dev/setup-context-mode.ps1`; sus herramientas se cargan en una conversación nueva de este proyecto. [Guía y contratos](docs/README.md).
