# Contratos, configuración y evidencia de memoria

[Publicación 0.11.5 y hotfix de memory_code](testing/release-0.11.5.md).
| Ubicación | Uso |
|---|---|
| [Windows y Defender en 0.11.5](reference/windows-defender.md) | Verificación de los ejecutables, actualización y diagnóstico del observador. |
| [Versión 0.11.0](testing/release-0.11.0.md) | Cambios, compatibilidad, empaquetado y validación del índice para Odoo y proyectos de escritorio. |
| [Lenguajes y filtros](testing/codebase-languages-0.10.0.md) | Evidencia del desarrollo previo a 0.11.0 para Python/Odoo, TypeScript, JavaScript, HTML y CSS. |
| [JSON y formatos adicionales](testing/codebase-extra-formats-0.10.0.md) | Evidencia del desarrollo previo a 0.11.0 para JSON, PowerShell, Markdown, Java, C# y MSBuild. |
| [Plan de Codebase Intelligence 0.10.0](plan-codebase-intelligence-0.10.0.md) | Plan y criterios implementados para indexar repositorios grandes, seleccionar contexto y analizar el impacto de cambios en Rust. |
| [Evidencia de Fase 0 de Codebase Intelligence](testing/codebase-intelligence-phase0-0.10.0.md) | Referencia 0.9.0 congelada, corpus reservado y repositorios de 10.000 y 100.000 archivos verificados. |
| [Evidencia de Fase 1 de Codebase Intelligence](testing/codebase-intelligence-phase1-0.10.0.md) | Índice Rust persistente por CLI, esquema 6, migraciones y purga comprobados. |
| [Evidencia de Fase 2 de Codebase Intelligence](testing/codebase-intelligence-phase2-0.10.0.md) | Impacto por función, resolución conservadora por crate y recorridos inversos acotados. |
| [Evidencia de Fase 3 de Codebase Intelligence](testing/codebase-intelligence-phase3-0.10.0.md) | Contexto por tarea y memoria vigente, paridad CLI/MCP y herramienta `memory_code`. |
| [Evidencia de Fase 4 de Codebase Intelligence](testing/codebase-intelligence-phase4-0.10.0.md) | Reconciliación incremental, cola del worker, recuperación y ensayos de 10.000 y 100.000 archivos. |
| [Evidencia de Fase 5 de Codebase Intelligence](testing/codebase-intelligence-phase5-0.10.0.md) | Pistas automáticas acotadas, presupuesto compartido, controles y peticiones al proveedor simulado. |
| [Corrección de la omisión de pistas](testing/codebase-intelligence-phase5-admission-fix-0.10.0.md) | Captura y encolado atómicos; regresión roja/verde con tres demoras forzadas y revalidación nativa. |
| [Evaluación original de Fase 6 de Codebase Intelligence](testing/codebase-intelligence-0.10.0.md) | Evidencia histórica de B5 y sus metas fallidas, conservada sin cambios. |
| [Correcciones y cierre de la Fase 6](testing/codebase-intelligence-fixes-0.10.0.md) | Candidato final aprobado en calidad, latencia, presupuesto, suite y gestión. Conserva los fallos históricos y sus límites. |
| [Instalación real y validación en Codex](testing/host-installation-0.10.0.md) | Runtime 0.10.0 instalado, datos conservados, hooks revisados y MCP reconectado en la app y el hilo principal. |
| [Referencia](reference/context-contract.md) | Contratos, esquemas y ejemplos de configuración vigentes en `reference/`. |
| [Historial](history/README.md) | Plan, fases, informes congelados y diseños anteriores en `history/`. |
| [Pruebas](../tests/README.md) | Comandos de verificación y dependencias de los fixtures. |
| [Lifecycle y GUI de 0.8.0](testing/lifecycle-and-gui.md) | Matrices CLI/backend y pruebas manuales de GUI, con sus límites y limpieza. |
| [Desarrollo](../scripts/dev/setup-context-mode.ps1) | Instalador y cliente de Context Mode en `scripts/dev/`. |

Los datos de recuperación compartidos por Rust y Python están en [tests/fixtures/retrieval-corpus.json](../tests/fixtures/retrieval-corpus.json).

## Nombre del paquete

El nombre actual es `cdx-mem`. Los informes JSON, las rutas de artefactos congelados y los diagnósticos congelados de latencia y hardlinks de fase 7 conservan el nombre que tenían al generarse. Sus huellas y resultados corresponden a esos artefactos. Los dominios de hash persistidos también se conservan para mantener los IDs de proyectos, recuerdos y trabajos. Los alias de variables y la detección de procesos anteriores forman parte de la compatibilidad del cambio de nombre.

La regresión de compatibilidad se ejecuta con `py -3.13 -B tests/memory_rename.py --previous-binary RUTA_AL_EJECUTABLE_ANTERIOR --artifacts CARPETA_NUEVA`. Usa un perfil temporal para comprobar los IDs, la idempotencia, los enlaces existentes, las variables antiguas, las exclusiones de captura y el bloqueo de clientes previos durante el mantenimiento.

## Memory Branches en 0.9.0

[Contrato vigente](reference/branches-contract.md). La memoria combina la rama activa con el ámbito compartido. La promoción conserva versiones y el archivado de ramas eliminadas conserva el historial. Memoria schema 5, contexto 2 y nueve herramientas públicas.

Las Fases 1 a 5 de 0.10.0 añaden el [índice de código incremental, contexto por tarea, pistas automáticas y análisis de impacto](reference/codebase-contract.md) con SQLite en esquema 6. El catálogo MCP tiene diez herramientas públicas, incluida `memory_code`.

0.11.0 amplía el análisis estructural a Odoo y proyectos de escritorio e incorpora filtros de rutas. Mantiene memoria 6, contexto 2 y worker 2; reconstruye los hechos sintácticos incompatibles durante la siguiente indexación. Consulta el [contrato vigente](reference/codebase-contract.md) y los ejemplos de [Odoo](reference/codebase.odoo.config.example.json) y [escritorio](reference/codebase.desktop.config.example.json).

## Memory Checkpoint en 0.8.0

La [guía de uso](../README.md#retomar-el-trabajo-con-memory-checkpoint) describe la consolidación explícita por MCP. [El contrato de contexto](reference/context-contract.md#continuidad-entre-sesiones-en-080) cubre la invocación corta y la prioridad de pendientes. Ese hito mantuvo memoria 4 y contexto 1. La versión 0.9 añade los ámbitos de rama descritos arriba. Vuelve a compilar si cambias el `SKILL.md` de `memory-checkpoint` porque el hook usa la misma guía integrada en el ejecutable.

## Antecedentes

cdx-mem 0.7.0 añade búsqueda híbrida FTS5 y grafo sobre el paquete 0.6, que incorporó empaquetado y gestión asistida sobre el contexto automático, el observador opcional y el acceso progresivo por MCP. El [contrato de lifecycle](reference/lifecycle-contract.md) describe la implementación y sus condiciones; sus pruebas integradas y de escritorio se acreditan por separado en fase 6. La fase 4 conserva sus 147 pruebas Rust, ocho grupos integrados y extracción real aprobados; [informe](history/fase4-memoria.md) y [contrato](reference/observer-contract.md). El observador está desactivado por defecto.

## Grafo de memoria de 0.7

[Contrato actual](reference/graph-contract.md): conceptos y dependencias explícitas, archivos indexados automáticamente, búsqueda híbrida y `memory_related` con caminos acotados. Memoria SQLite schema 5 en 0.9.0; las evidencias de fases anteriores se conservan como históricas. El contexto automático sigue siendo léxico.

## Paquete y gestión de fase 6

La [validación de fase 7](history/fase7-memoria.md) añade 206 pruebas Rust, nueve grupos lifecycle por CLI/backend y comprobación real del detalle automático desde el compositor de escritorio sobre el core `da26269e`. Sus métricas distinguen handlers de hooks, arranque completo, recuperación léxica y costes desconocidos; no se acredita ahorro ni recuperación semántica general.

`build.ps1` compila memoria. `build.ps1 -BinaryPath RUTA` permite empaquetar un ejecutable 0.11.5 ya revisado sin ejecutar Cargo. `bin/runtime.json` schema 2 vincula versión, SHA256 completo del ejecutable, DLL del relay y fuente. El launcher estable `bin/cdx-mem.ps1` verifica esa identidad y ejecuta una copia inmutable fuera de la caché, bajo `$CODEX_HOME/memory/cdx-mem/runtimes/<version-sha16>/cdx-mem.exe`, con `relay-<sha16>.dll` en el mismo directorio. La DLL .NET Framework se compila durante el build con Windows PowerShell 5.1 y el arranque solo la carga. La compatibilidad declarada es worker 2, memoria 6, contexto 2 y lifecycle 1.

`build.ps1 -Test` compila el auxiliar `examples/memory-token-counts.rs` para medir los catálogos con `o200k_base`. Para ejecutar `tests/memory_schema_cost.py` por separado, compílalo antes con `cargo build --release --locked --example memory-token-counts`. El auxiliar no se distribuye con el plugin.

`manage-memory.ps1` ofrece `Install`, `Update`, `Status`, `Uninstall` y `Purge`, con `-CodexHome`, `-CodexExe`, `-DatabasePath`, `-Project`, `-MarketplaceRoot` y salida `-Json`. Se mantiene `cdx-mem@alias-local`. `Update` rechaza un plugin nativamente deshabilitado antes de mutar mantenimiento/config/caché; `Install` representa activación explícita. El retiro asistido conserva base y runtimes. Un rollback incompleto conserva mantenimiento y devuelve el token y backup, sin copiar auth ni el config global.

MCP y los hooks de tipo command usan `node.exe` con `bin/cdx-mem.cjs` y requieren Node.js 22 o posterior, sin dependencias npm ni red. El bootstrap conserva stdio binario y deja la caché antes de iniciar Rust. La CLI y la publicación del gestor conservan Windows PowerShell 5.1 con el relay precompilado. Ambos launchers verifican los mismos SHA y metadatos; MCP conserva `required:false` y la gracia global de Codex no se modifica. `Install` y `Update` comprueban Node en preflight; `Status`, `Uninstall` y `Purge` usan Rust directamente y funcionan sin Node.

Cierra clientes de versiones anteriores antes de actualizar. Mantenimiento, activación y purga cambian generaciones y exigen reconexión MCP; una conexión viva no prueba vigencia. La purga exige `-ConfirmProjectId` obtenido del ámbito verificado, conserva los demás proyectos y bloquea A mediante una cerca contra actores anteriores. `lifecycle reenable-project` requiere confirmación explícita y sesiones nuevas. `physical_cleanup_pending` reconoce las limitaciones de SQLite/WAL y de copias externas.

El retiro nativo directo no llama al lifecycle asistido. Con sesiones cerradas y sin trabajo válido, la salida usa lease de 15 segundos e inactividad de 60; el fixture previsto admite hasta 90 segundos. La [validación de fase 6](history/phase6-validation.json) incluye evidencia propia de la app real tras la revisión de hooks y el reinicio confirmados por el usuario. Las pruebas propias de PS5.1 y Node acreditan bytes/argv/exit/CWD y eliminación de caché con el hijo vivo.

## Contexto automático de fase 5

[Contrato](reference/context-contract.md), [ejemplo](reference/context.config.example.json), [schema](reference/context.schema.json) e [informe](history/fase5-memoria.md). La versión 0.5.0 aporta un índice breve al iniciar, detalles léxicamente relevantes al enviar el prompt y reinyección de detalles vigentes tras compactación/reapertura. No incorpora embeddings en el producto: la evaluación adicional de paráfrasis conserva sus resultados negativos y el PoC semántico permanece aislado.

Los límites y opt-outs se consultan con `context status`. `retrieve CONSULTA --limit 5` muestra puntuación y selección sin registrar entregas. El estado de contexto usa tablas complementarias versión 1 sobre la base de memoria schema 3. Los handlers que emiten contexto desactivan el spilling del host y aplican sus propios límites completos.

## Observador de fase 4

El observador requiere Codex CLI 0.174.0 o posterior y verifica el certificado antes de habilitarse o reanudar el trabajo. Al cambiar el ejecutable de Codex, vuelve a ejecutar `observer certify`. Consulta el [diagnóstico de Windows](reference/windows-defender.md) para distinguir un bloqueo de seguridad de una versión incompatible.

La [plantilla efectiva](reference/observer.config.example.json) añade `observer` junto a `capture`. Primero se ejecuta `observer certify`; la certificación usa respuestas sintéticas locales y no consume inferencia externa. Después, `observer enable` activa la extracción automática de eventos nuevos. Se puede inspeccionar con `observer status`, `observer jobs` y `observer inspect ID`, o desactivar con `observer disable`. `worker stop` detiene el proceso y bloquea el autoarranque hasta `worker start`.

`observer resume` abre una época nueva y no reproduce el backlog. `observer retry ID...` es la única vía explícita para reintentar trabajos seleccionados, con fuentes vigentes y un presupuesto nuevo. Reiniciar no borra pausas por cuota, autenticación, aislamiento o consumo desconocido.

El transporte utiliza el Codex instalado y sus credenciales actuales. `CDX_MEM_CODEX_EXE` permite indicar su ejecutable nativo; `CDX_MEM_OBSERVER_RUNTIME` y `CDX_MEM_OBSERVER_CERTIFICATE` seleccionan rutas locales de runtime y certificado. Son variables del proceso, no comandos ejecutables aceptados desde el repositorio. `CDX_MEM_OBSERVER_TEST_ENDPOINT` está reservado al fixture de loopback con autenticación ficticia. No se copian credenciales.

En Codex 0.174, las instrucciones globales de `CODEX_HOME/AGENTS.md` pueden impedir el aislamiento. El observador exige que Codex informe cero fuentes de instrucciones y se pausa antes de generar si detecta alguna. Los documentos del proyecto sí se excluyen con el perfil probado. El estado indica este motivo como `isolation`; la memoria explícita por MCP continúa disponible.

Los límites predeterminados son cuatro despachos por hora/proyecto, 18.000 caracteres de entrada, cinco candidatos, 32 KiB de salida final aceptada y un lease de 120 segundos. El watchdog es configurable; thread/sample de Codex 0.174 impone además un máximo interno de 30 segundos por muestra. Las reservas de tokens y el uso reportado se muestran separados: no existe un tope duro de tokens de salida en la API usada de Codex 0.174.0. Una caída después del despacho requiere recuperación explícita; no hay replay automático.

## Acceso progresivo y evidencia de fase 3

Las diez herramientas públicas son `memory_code`, `memory_branches`, `memory_related`, `memory_search`, `memory_timeline`, `memory_get`, `memory_save`, `memory_update`, `memory_forget` y `memory_status`. `capture_event` y `hook_event` están reservadas a hooks y no aparecen en los catálogos recibidos por el proveedor, tampoco en el ensayo Code Mode. Las fechas de recuerdos usan segundos Unix `[since,until)`; las de captura mantienen milisegundos. Los intervalos continúan con `cursor` y `limit`, sin repetir filtros. El detalle conjunto acepta de uno a cinco IDs únicos y devuelve todos o un error sin cuerpos parciales.

[Contratos](reference/contracts.schema.json) documenta también el máximo combinado de 7.500 caracteres visibles de un recuerdo y las claves de idempotencia no vacías. Las restricciones se validan en Rust aunque Codex transforme el schema que expone al proveedor. `memory_status` distingue cola preparada, observador deshabilitado y consumo no medido.

La [validación de Codebase Intelligence 0.10.0](testing/codebase-intelligence-phase3-0.10.0.md) añade contexto por tarea y memoria vigente a las conversaciones nuevas. La [validación histórica](history/phase3-validation.json) reúne las 99 pruebas Rust de aquella entrega y su cierre de revisión. [Acceso progresivo](history/phase3-progressive.json) acredita sesiones distintas, procedencia, filtros, cursores, límites, conflictos y aislamiento. [Coste](history/phase3-schema-cost.json) mide catálogos nativos y peticiones reales de Codex con controles sin MCP/MCP vacío/plugin; sus tokens `o200k_base` son tamaños de representación, no facturación ni ahorro. Code Mode completó discovery y `memory_search` real, sin acreditar captura o reinyección contextual.

[Protocolo](history/phase3-protocol.json), [memoria explícita](history/phase3-mock.json), [paquete](history/phase3-package.json), [captura](history/phase3-capture.json), [worker](history/phase3-worker.json), [cierre abrupto](history/phase3-abort.json), [CLI](history/phase3-cli.json) y [latencia](history/phase3-latency.json) conservan resultados del mismo binario final. La latencia de las muestras varió; el informe documenta tanto la muestra final como el objetivo no alcanzado por el binario provisional. No hay garantía de latencia estable.

## Configuración que usa el runtime

El archivo efectivo por proyecto es **`.codex/memory.json`**, bajo la raíz del ámbito resuelto. La [plantilla de captura](reference/capture.config.example.json) contiene los campos admitidos:

```json
{
  "capture": {
    "enabled": true,
    "exclude_paths": ["private/", "customer-secrets/"]
  }
}
```

Sin ese archivo, la captura está habilitada con la política predeterminada. `enabled` y `exclude_paths` permiten desactivarla o excluir material asociado a rutas visibles. Un archivo ilegible o inválido deja la captura sin registrar ese evento y conserva el funcionamiento de la operación original; el diagnóstico permite investigar el hueco.

| Variable | Efecto |
|---|---|
| `CDX_MEM_CAPTURE=0` | Desactiva la captura del proceso. |
| `CDX_MEM_OBSERVER=1` | Marca un proceso observador para excluir sus eventos; no activa IA. |
| `CDX_MEM_CAPTURE_TRACE=1` | Activa trazas acotadas de captura, con códigos y tiempos, sin el contenido capturado. |

[config.defaults.json](history/config.defaults.json) y su [schema](history/config.schema.json) siguen siendo **documentos de diseño que el ejecutable no carga**. Sus presupuestos de recuperación, latencia y observador no son opciones activas de `.codex/memory.json` ni resultados de ahorro. La captura habilitada de ese documento refleja ahora el comportamiento de la fase 2; el observador permanece deshabilitado.

## Captura, worker y compactación

La captura conserva sesión, agente, orden y resultado conocido, con deduplicación de entregas. Una respuesta fallida no se convierte en éxito. Los fallos de almacenamiento o de arranque del worker no cambian el resultado de la herramienta original; aparecen en el diagnóstico de captura.

El worker mantiene un bloqueo del sistema operativo por base y comprueba identidad del proceso y heartbeat. `worker stop` deshabilita su autoarranque hasta un `worker start` explícito; los hooks pueden seguir guardando eventos. `SessionEnd` libera la sesión correspondiente sin detener trabajo compartido. La salida por inactividad usa clientes y trabajo válido; los lotes preparados que esperan proveedor no ejecutan inferencia.

Las reclamaciones de preparación pueden recuperarse tras una caída, y la creación del lote se confirma junto con su acuse en una transacción. Los eventos admitidos cuyo cierre no llegó se consolidan cuando vence el lease de su cliente, conservando señales de contexto incompleto. Trabajos y lotes vencen como máximo cinco minutos desde el encolado o al caducar su primera fuente; la comprobación incluye el prompt copiado y snapshots v2 anteriores. Los eventos tienen retención de contenido de 24 horas.

`PreCompact` y `PostCompact` registran los límites de compactación y el reinicio de contexto. La fase 2 conserva esa evidencia; la reinyección automática de recuerdos corresponde a la fase 5. El catálogo del proveedor simulado no expone la herramienta nativa `apply_patch`: los fixtures del normalizador no sustituyen una comprobación de esa vía completa. La [prueba histórica de escritorio](../target/memory-phase6/desktop-injection-final/result.json) acredita índice al inicio y detalle para una petición humana. La [validación manual de 0.8.0](testing/lifecycle-and-gui.md) añade corrección y reinyección de la revisión vigente tras compactación desde la GUI.

## Contratos y evaluación

[contracts.schema.json](reference/contracts.schema.json) documenta `SaveInput`, `SourceInput`, `Memory`, resultados de búsqueda y los contratos de captura. Los argumentos públicos de memoria no aceptan un proyecto arbitrario: el ámbito se obtiene de la conexión verificada o `--project`. `SourceInput` admite campos ausentes o `null`; omitir `kind` usa `finding`. Los límites definitivos se validan en Rust en bytes UTF-8; `maxLength` de JSON Schema cuenta caracteres y se acompaña de `x-maxUtf8Bytes`.

[retrieval-corpus.json](../tests/fixtures/retrieval-corpus.json) conserva el snapshot congelado de 20 recuerdos y 30 consultas con aislamiento, reemplazo y olvido. Su evaluación está en el [informe de fase 5](history/fase5-memoria.md), no en la antigua etiqueta de estado del archivo. La recuperación léxica pasó el corpus original, pero el conjunto independiente de diez paráfrasis positivas recuperó 0/10. Eso no acredita semántica general. El PoC local de embeddings mejoró candidatos sin validar una política de inyección; permanece fuera del producto y no se descarga desde hooks.

[capabilities.json](history/capabilities.json) separa implementación, ejecución comprobada y capacidades sin probar. Los informes siguientes son **evidencia histórica de fase 2**; [phase2-validation.json](history/phase2-validation.json) conserva sus 85 pruebas Rust, compilación y cierre de revisión. Los siete informes que ejecutan memoria coinciden con SHA-256 histórico `d764da1d…`; compactación es una sonda separada de campos del host.

| Informe en `docs/history/` | Alcance |
|---|---|
| `phase2-worker.json` | Singleton, arranque/parada, caída real tras claim y recuperación. |
| `phase2-capture.json` | Captura y atribución por sesión/agente. |
| `phase2-latency.json` | Latencia por componentes con el worker parado. |
| `phase2-abort.json` | Interrupciones y cierres ausentes. |
| `phase2-protocol.json` | Contratos y transporte MCP. |
| `phase2-mock.json` | Recorridos de Codex CLI con proveedor simulado. |
| `phase2-package.json` | Paquete e instalación local. |
| `phase2-compact.json` | Eventos de compactación y continuidad de captura. |

Las mediciones comparan dos caminos: arranque de PowerShell con hook nativo y llamada MCP stdio con captura persistida. No descomponen por separado el coste de cada función interna. Con el worker parado se excluyen su arranque y la concurrencia de preparación. No representan el tiempo completo de una tarea, el coste del observador ni ahorro de tokens.

## Context Mode utilizado para desarrollar

Se usó el paquete oficial Context Mode 2.2.25 por MCP stdio para indexar y consultar código con Node global 26.15.1 y datos locales aislados. La fase 2 conserva [baseline de almacenamiento](../target/memory-phase0/phase2-storage-baseline.json) y [revisión del worker](../target/memory-phase0/phase2-worker-review.json). La fase 3 conserva [MCP inicial](../target/memory-phase0/phase3-mcp-baseline.json), [acceso progresivo](../target/memory-phase0/phase3-access-review.json), [MCP implementado](../target/memory-phase0/phase3-mcp-implementation.json) y [confirmación transaccional](../target/memory-phase0/phase3-ack-review.json), con index/search reales sin error. Context Mode es una herramienta de desarrollo separada del producto `cdx-mem`.

El [instalador local](../scripts/dev/setup-context-mode.ps1) comprueba Node ≥24.15, origen e integridad del paquete, y conserva los demás bloques de `.codex/config.toml`. Registra solo el MCP de este proyecto, sin hooks ni cambios globales. Una conversación nueva carga sus herramientas. El [cliente reproducible](../scripts/dev/context-mode-client.py) permite revisar una fuente directamente:

```powershell
py -3 scripts/dev/context-mode-client.py --node 'C:\Program Files\nodejs\node.exe' --path src/memory/worker.rs --source worker-review --query seal_abandoned --query inherit_handles --output worker-review.json
```

El directorio `target` contiene evidencia local regenerable y el runtime de esta herramienta; no se incluye en el paquete de memoria.
