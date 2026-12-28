# Fase 2: captura automática y worker durable

Estado: **implementada, probada y revisada**. `cdx-mem 0.2.0` captura material visible y prepara lotes autocontenidos. El observador permanece deshabilitado: `completed` en la cola significa preparación local terminada y el lote queda `awaiting_provider`. No significa recuerdo inferido ni llamada a un proveedor.

## Captura y almacenamiento

El [normalizador](../../src/memory/events.rs), el [runtime compartido](../../src/memory/capture_runtime.rs) y el [almacén durable](../../src/memory/capture_store.rs) admiten prompts, resultados de herramientas, errores, respuestas finales y ciclo de vida. El paquete incluye una sola [fuente de hooks](../../plugins/cdx-mem/hooks/hooks.json): comandos para eventos de sesión y MCP persistente para `PostToolUse`. La herramienta interna `capture_event` está oculta al modelo mediante visibilidad de aplicación; las seis herramientas públicas de memoria conservan su contrato.

Se filtran campos visibles admitidos, credenciales reconocidas y bloques propios de contexto antes de persistir. No se abren transcritos ni peticiones a modelos. Las herramientas de memoria y sesiones marcadas como observador quedan excluidas para cortar recursión. El filtrado textual es heurístico y no acredita la detección universal de secretos.

La normalización limita el hook bruto a 1 MiB y el payload a 8 KiB; el almacén limita cada evento serializado a 12 KiB. Cada lote tiene como máximo 32 eventos, 64 KiB y 18.000 caracteres. Los recortes quedan explícitos. Si falta identidad de origen se genera una entrega nueva con `identity_known=false`; no se deduplican para siempre dos prompts por tener el mismo texto.

El esquema SQLite pasa de v1 a v2 en una transacción y conserva los recuerdos manuales e índices FTS5. Proyecto, sesión, agente, turno y llamada delimitan los eventos. Los `PostToolUse` de subagentes obtienen el actor de `_meta.threadId` del host y conservan la sesión principal. El proyecto procede de `codex/sandbox-state`, nunca de la caché del plugin.

El paquete vacía `PLUGIN_DATA` solo en sus propios procesos para que hooks y MCP compartan `$CODEX_HOME/memory/cdx-mem/memory.sqlite3`, o `CDX_MEM_DB` si está definido. La CLI independiente conserva la precedencia `--db`, `CDX_MEM_DB`, `PLUGIN_DATA` y alternativa estable.

## Worker, recuperación y retención

El [worker](../../src/memory/worker.rs) mantiene un bloqueo real del sistema operativo por ruta canónica de base. El estado combina bloqueo, PID, nacimiento del proceso, token y heartbeat. Los lanzamientos concurrentes producen un único propietario. En Windows el proceso se inicia sin ventana y sin heredar pipes del padre; sus manejadores estándar se conectan a `NUL`.

Los clientes tienen leases de 15 segundos, los trabajos de 5 segundos y el heartbeat se renueva cada 2 segundos. Un trabajo se reclama con token. La inserción del lote y confirmación del trabajo comparten transacción; una lease antigua no puede confirmar trabajo reclamado por otro propietario. Matar al worker después del claim permite recuperar la preparación local sin duplicar el lote.

Si Codex desaparece sin `Stop` ni `SessionEnd`, al vencer la lease del cliente se sellan los eventos confirmados de cada turno. Esa lease se renueva con los hooks: un turno largo sin eventos también puede sellarse parcialmente. El lote conserva `incomplete=true` y causas explícitas en `gaps`; no se inventa la respuesta que faltó ni se afirma que el proceso murió. Los eventos de ciclo de vida solos no producen lotes. Un renombrado de proyecto no impide la recuperación, porque el worker usa la identidad y raíz guardadas.

El worker sale después de 60 segundos sin clientes ni trabajo preparable. Un lote esperando proveedor no lo mantiene vivo indefinidamente. `worker stop` persiste la parada y los hooks no la revierten; `worker start` la habilita otra vez. Se comprueba la llegada de trabajo al salir para evitar perder un arranque en ese límite.

El contenido de eventos caduca a las 24 horas. Trabajos y lotes caducan como máximo cinco minutos desde el encolado del trabajo y nunca después de la fuente más próxima a vencer, incluido el prompt copiado de otro lote. Las consultas excluyen contenido vencido y el mantenimiento limpia los snapshots. Esta es retención lógica de contenido recuperable, no una promesa de borrado forense de páginas SQLite o copias externas.

Un fallo de configuración, base bloqueada o almacenamiento no disponible deja continuar la operación original. Los hooks devuelven `{}`; no reemplazan resultados ni añaden contexto. Los diagnósticos acotados contienen códigos, transporte y tiempos, sin comandos, prompts ni texto del error.

## Uso y desactivación

```powershell
.\build.ps1
.\plugins\cdx-mem\bin\cdx-mem.exe worker status
.\plugins\cdx-mem\bin\cdx-mem.exe capture status
.\plugins\cdx-mem\bin\cdx-mem.exe capture events --limit 20
.\plugins\cdx-mem\bin\cdx-mem.exe capture batches --limit 10
.\plugins\cdx-mem\bin\cdx-mem.exe capture inspect ID_DEL_LOTE
.\plugins\cdx-mem\bin\cdx-mem.exe worker stop
.\plugins\cdx-mem\bin\cdx-mem.exe worker start
```

Para una ruta personalizada añade `--db RUTA`; para consultar otro proyecto usa `--project RUTA`. Las órdenes de inspección no arrancan el worker. `capture flush --session-id ID` sella lo disponible y `capture maintenance` ejecuta recuperación de leases y retención.

La configuración efectiva es `.codex/memory.json`, directamente como política o dentro de `capture`. [Ejemplo](../reference/capture.config.example.json):

```json
{"capture":{"enabled":true,"exclude_paths":["private/","customer-secrets/"]}}
```

Usa `enabled:false` o `CDX_MEM_CAPTURE=0` antes de abrir Codex para desactivar la captura. `CDX_MEM_OBSERVER=1` excluye una sesión identificada como observador. `CDX_MEM_CAPTURE_TRACE=1` añade diagnóstico de admisión sin contenido. El resto de parámetros del worker son constantes de esta entrega; el archivo de defaults de diseño no los configura.

Después de instalar o actualizar, revisa los hooks por el mecanismo normal de Codex y abre una sesión nueva. Detén el worker antes de sustituir el ejecutable en Windows. Las pruebas usan perfiles aislados y confianza concedida únicamente a su fixture; no cambian hooks globales ni la confianza del perfil del usuario.

## Evidencia

El binario final y su copia empaquetada comparten SHA-256 `d764da1db45b84b30cb1c67257f57310bdced2ec0968cb856afe0f9b5cc277ad`. Las trazas provisionales se conservan separadas bajo `target/memory-phase2/` y no sustituyen los resultados finales. [Resumen de validación del núcleo](phase2-validation.json).

| Comprobación | Evidencia reproducible |
|---|---|
| Rust, formato y Clippy | 85 pruebas aprobadas: 28 unitarias históricas, 51 de memoria y 6 de integración histórica. Incluye cruce de caducidad de evento y prompt, compatibilidad v2 y recuperación sin cierre. |
| Protocolo y regresión manual | [Protocolo](phase2-protocol.json), [conversaciones simuladas](phase2-mock.json) e [instalación](phase2-package.json). |
| Captura del paquete real | [Resultado](phase2-capture.json): dos sesiones nuevas con subagentes, prompts, respuestas finales, error ejecutado, edición por terminal y salida MCP. Misma base y separación de proyectos; desactivación por configuración y entorno. |
| Durabilidad y fallos | [Resultado](phase2-worker.json): singleton, duplicados, muerte después del claim, recuperación de lease, un lote por trabajo, parada persistente, inactividad, retención y fallo de almacenamiento. |
| Codex termina antes de Stop | [Resultado](phase2-abort.json): concurrencia, supervivencia del mismo worker y preparación automática incompleta sin nuevo hook ni arranque. |
| Compactación | [Sonda](phase2-compact.json): `PreCompact` y `PostCompact` realmente emitidos por CLI 0.174. No acredita reinyección de memoria. |
| Latencia por componentes | [Resultado](phase2-latency.json): comando Windows frío y MCP stdio caliente, con eventos persistidos y worker detenido para aislar captura. |

La captura instalada produjo **28 eventos y 4 lotes** en dos sesiones con subagentes; las tres variantes de desactivación añadieron cero eventos. La prueba de cierre abrupto confirmó que antes del kill no había lote y quedaban 11,626 segundos de lease. El mismo PID y nacimiento del worker prepararon el lote incompleto 12,331 segundos después, sin nuevos hooks ni `worker start`; la otra conversación quedó completa y separada.

| Camino medido | Muestras | p50 | p95 |
|---|---:|---:|---:|
| PowerShell frío + hook Windows | 8 | 548,357 ms | 569,631 ms |
| MCP stdio nativo + captura | 20 | 56,989 ms | 69,647 ms |

El primer RPC MCP tardó 131,227 ms y permanece incluido entre las muestras; se informa aparte por inicialización perezosa. p50 usa la mediana y p95 rango más próximo. Se cumplieron los objetivos de componentes de 750/100 ms en esta muestra; no es una garantía sobre una sesión completa ni sobre otras cargas.

Reproducción completa sin cuota de modelos:

```powershell
.\build.ps1 -Test
```

También se pueden ejecutar por separado `tests/memory_worker.py`, su opción `--measure-hooks`, `tests/memory_capture_e2e.py`, `--abort-before-stop` y `--probe-compact`. `--artifacts` exige una carpeta nueva para conservar resultados. Los scripts detienen sus propios workers al finalizar.

La compilación necesita Windows, PowerShell ≥7.3 y Rust/MSVC ≥1.101. Las pruebas también requieren Python ≥3.11 con `py` y Codex CLI en `PATH`. El build comprueba explícitamente cada código de salida; se verificó la propagación de un fallo nativo con la preferencia automática desactivada y también la salida JSON de Cargo.

## Revisión y límites

Tres subagentes separaron almacén, worker y pruebas. Se utilizó Context Mode 2.2.25 por MCP con Node 26.15.1 para indexar y buscar el almacén y el worker: evidencias locales `target/memory-phase0/phase2-storage-baseline.json`, `phase2-worker-review.json` y `phase2-retention-review.json`. La herramienta está registrada solo en este proyecto; la sesión ya abierta no incorpora herramientas nuevas y se usó el cliente MCP local reproducible.

Se supervisó el chat de revisión `01a2b1f6-ac7f-7933-94d8-112411c0397e`. Encontró que un snapshot podía sobrevivir unos minutos a su fuente; la corrección limita las caducidades y prueba el cruce de plazos. El revisor contrastó el código, hash final y siete informes, y cerró **sin hallazgos materiales pendientes**. [Cierre conservado](phase2-review.json). Fue una revisión de solo lectura; no ejecutó las suites por su cuenta.

Límites: proveedor local simulado para comprobar procesos y hooks, sin inferencia ni consumo de cuota de modelos. La prueba con OpenAI de fase 1 sigue siendo evidencia histórica del guardado explícito. El catálogo del proveedor simulado no anuncia edición nativa `apply_patch`: se comprueba edición real por terminal, no esa ruta nativa. Code Mode completo y escritorio requieren ensayos propios. La retención de 24 horas se prueba con timestamps preparados; no se esperaron 24 horas reales. Se prueban base bloqueada y ruta no disponible, sin forzar disco lleno.

Las latencias por componentes excluyen inferencia, arranque del worker y coste total de una conversación. El primer RPC MCP puede presentar inicialización perezosa y se informa aparte. No se ha demostrado ahorro neto de tokens.

La línea base anterior a esta fase contiene 121 archivos verificados en `target/memory-baseline/phase1-20261226T112705Z`, inventario SHA-256 `7b8edf4bdfd11ae125262aca1b0d6132b3eea55550d31f7b7e9ec5d28e6d6ee8`. Los informes `milestone-*.json` de fase 1 conservan sus hashes originales.

La siguiente fase es MCP progresivo; la extracción automática corresponde a fase 4 y el recuerdo contextual a fase 5. El [plan actualizado](plan-memoria-persistente.md) conserva esas puertas pendientes.
