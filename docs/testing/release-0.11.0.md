# cdx-mem 0.11.0: índice para Odoo y proyectos de escritorio

## Cambios

- Análisis estructural para Python y XML de Odoo, TypeScript/JavaScript, HTML/CSS, JSON, PowerShell, Markdown, Java, C# y proyectos MSBuild. Rust conserva su parser y resolución existentes.
- Filtros `codebase.include_paths` y `codebase.exclude_paths` en `.codex/memory.json`, independientes de la captura. Las exclusiones tienen prioridad y se mantienen `.gitignore` y las protecciones de rutas sensibles.
- Relaciones estáticas conservadoras entre fuentes Python/ES, modelos y XML IDs de Odoo, y clases CSS enlazadas desde HTML. Los destinos dinámicos o ambiguos no se dan por resueltos.
- Consultas JSON Pointer que conservan índices y escapes de claves, sin confundir el fragmento con una ruta externa al proyecto.

El [contrato](../reference/codebase-contract.md#lenguajes-y-relaciones-estáticas) detalla los símbolos, rangos y límites de cada formato. Las 25 extensiones con parser son:

```text
.rs .py .xml .ts .tsx .mts .cts .js .jsx .mjs .cjs .html .htm .css
.json .ps1 .psm1 .psd1 .md .java .cs .csproj .props .targets .slnx
```

El [ejemplo Odoo](../reference/codebase.odoo.config.example.json) incluye solo `custom_addons/**/*.py` y `custom_addons/**/*.xml` y excluye `odoo-src/**`. El [ejemplo de escritorio](../reference/codebase.desktop.config.example.json) incluye 22 extensiones (todas las anteriores salvo `.rs`, `.py` y `.xml`) y excluye JavaScript/CSS minificados. Ambos son ejemplos para fusionar con la configuración del proyecto; no se aplican automáticamente a todos los proyectos.

## Compatibilidad y actualización

Se mantienen memoria SQLite 6, contexto 2, worker 2, metadata de runtime 2 y relay ABI 1. Los recuerdos, revisiones y relaciones conservan sus identificadores. Los hechos sintácticos y el grafo usan versión 3; la siguiente reconciliación reconstruye las entradas incompatibles y las consultas esperan una publicación válida.

El ejecutable contiene los parsers. La indexación no ejecuta scripts, importa módulos, evalúa MSBuild, resuelve el registro de Odoo ni descarga referencias JSON. Admite fuentes UTF-8. JSONC/JSON5, `.jsm` y soluciones clásicas `.sln` no tienen parser; las cachés Python `.pyc`/`.pyo` tampoco son fuentes analizadas. Los demás archivos de texto admitidos pueden conservar solo su ruta cuando los filtros los incluyen.

Para actualizar otro host Windows, descarga `main` y compila desde la raíz del repositorio con las [dependencias del proyecto](../../README.md#compilar-e-instalar-la-memoria):

```powershell
git pull --ff-only origin main
pwsh -NoProfile -File .\build.ps1
```

El build genera `plugins/cdx-mem/bin/`, los launchers con sus SHA256 vinculados y las copias de gestor/relay. Estas salidas se regeneran y siguen excluidas de Git. `build.ps1 -BinaryPath RUTA` también admite un ejecutable revisado de esta misma versión.

Cierra los clientes anteriores y usa el gestor para actualizar la instalación, indicando el proyecto Odoo o de escritorio al que corresponde la memoria:

```powershell
pwsh -NoProfile -File .\manage-memory.ps1 -Action Update -MarketplaceRoot "$PWD" -Project "C:\ruta\al\proyecto" -Json
```

Reconecta MCP después de actualizar. Compilar o hacer push no cambia las instalaciones activas.

## Artefacto y validación

El ejecutable Windows de esta entrega declara `cdx-mem 0.11.0` y tiene SHA256 `2822ec546c5e93832d36b866c8ffa0d70fca52b702c0071ccca368d31edb0e47`. La copia bajo `plugins/cdx-mem/bin/runtime/0.11.0-2822ec546c5e9383/` coincide con `target/release/cdx-mem.exe`. Los dos launchers incorporan el mismo vínculo de versión y huellas; también se comprobaron la DLL, su fuente y la copia del gestor.

| Comprobación | Resultado |
|---|---|
| Formato y Clippy `--release --all-targets -D warnings` | Correctos. |
| Rust `--release --locked --all-targets -- --test-threads=2` | 343 pruebas del ejecutable y una del ejemplo correctas; seis pruebas manuales omitidas. |
| Launchers PowerShell 5.1 y Node | Stdio, argumentos, código de salida y continuidad al eliminar la caché correctos. |
| Lenguajes y filtros | 15 comprobaciones y 29 consultas CLI/MCP correctas, incluidos Odoo, JSON Pointer, privacidad y reconstrucción de cachés anteriores. |
| Contexto e impacto de código | 36 y 33 comprobaciones correctas, respectivamente. |
| Smoke de código | 15 comprobaciones CLI y cinco de MCP/hooks/incrementalidad; archivos analizados `[4, 0, 3, 0]`. |
| Paquete instalado en Codex CLI 0.174.0 | Cuatro sesiones nuevas, una base persistente y aislamiento correctos; respuestas locales simuladas. |
| Protocolo, grafo, ramas, worker, IPC y worker programado | Correctos, incluida autonomía después de terminar el Job del MCP y limpieza del worker propio. |
| Captura normal, cancelación y compactación | Correctas con perfiles y carpetas de ensayo aislados. |
| Admisión | Control y tres demoras SQLite correctos; captura e indexación admitidas juntas. |
| Incrementalidad y recuperación, 64 archivos | 26 comprobaciones del árbol mixto y controles auxiliares correctos; no acredita escala 10k/100k. |
| Aislamiento de rutas, acceso progresivo y catálogo nativo | Correctos. |
| Observador | Los ocho grupos nativos correctos con respuestas locales simuladas. |
| Corpus léxico y autocomprobaciones de evaluación | Correctos; no miden recuperación semántica general. |
| Contexto automático, reanudación y compactación | Correctos, incluidos los controles nativos de pistas de código. |
| Lifecycle: actualización, retiro y purga | Bloqueado al preparar la migración por tres clientes de la instalación activa 0.10.0, ajenos a las fixtures. No acredita estos grupos para 0.11.0. |

El primer build compila el binario con `build.ps1 -Test`; la repetición usa `build.ps1 -BinaryPath target/release/cdx-mem.exe -Test` sobre ese mismo ejecutable. Los logs locales son `target/release-0.11.0-build-test.log`, `target/release-0.11.0-build-test-verified.log` y `target/release-0.11.0-integration-completion.log`. Los artefactos de ensayo se mantienen fuera de Git.

Las comprobaciones de versión de lifecycle, actualización y medición nativa esperan 0.11.0. La prueba del worker programado reutiliza el lector de manifiestos IPC que espera ante un archivo ausente o bloqueado temporalmente, con plazo acotado; el lector conserva su autocomprobación con bloqueo exclusivo y rechaza JSON inválido. El primer ensayo completo detectó esa lectura bloqueada; su fixture se limpió correctamente y la prueba corregida pasó de forma independiente.

La segunda ejecución llegó hasta captura: el control de aislamiento detectó hooks/plugins del perfil real entre los ancestros de `%TEMP%`. El runner ahora pasa carpetas de artefactos bajo `target` a las tres variantes de captura, conservando ese control. Las comprobaciones desde captura hasta contexto se completaron con las mismas opciones y el mismo binario, sin repetir las pruebas Rust ya correctas. No se modificó el perfil real para hacer pasar las pruebas.

Lifecycle rechazó la actualización con `lifecycle_prepare` y `dataPreserved:true` después de cerrar los clientes 0.5 de su propia fixture. El inventario posterior solo encontró los tres procesos 0.10.0 de la instalación real, iniciados antes del ensayo. La comprobación conservadora no puede atribuirlos a esa base temporal. La limpieza de la fixture también quedó bloqueada al intentar abrir su base antigua; sus archivos de evidencia se conservan bajo `target/release-0.11.0/lifecycle/`, sin procesos de memoria propios activos. Para repetir esta suite hay que cerrar primero los clientes anteriores; no se relajó el guard de migración ni se cerraron procesos ajenos.

## Alcance de la evidencia

Los informes de [lenguajes y filtros](codebase-languages-0.10.0.md) y [formatos adicionales](codebase-extra-formats-0.10.0.md) conservan las versiones y huellas de los ejecutables usados durante el desarrollo anterior a 0.11.0. Los resultados históricos de escala 10k/100k, recuperación y GUI de 0.10.0 no acreditan esas mismas mediciones para los nuevos formatos. No se ha validado esta versión en el otro host Windows del usuario.
