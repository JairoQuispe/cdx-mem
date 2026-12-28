# Fase 3: MCP y acceso progresivo

Estado: **implementada, probada y revisada**. `cdx-mem 0.3.0` ofrece siete herramientas públicas por MCP y acceso progresivo. El binario y la copia empaquetada comparten SHA-256 `24ec144c41c4661dc831975c841fda45fc6e4664b9c5ab497811f3d2a75966a4`. [Validación consolidada](phase3-validation.json).

## Contrato de acceso

El recorrido es `memory_search → memory_timeline → memory_get`: índice breve, contexto cronológico cuando haga falta y detalle seleccionado. Se conservan guardado, corrección, olvido y estado. La captura sigue separada en `capture_event`, visible solo para la aplicación; el observador con IA permanece deshabilitado.

`memory_search` conserva `query` y `limit` y añade filtros `kind`, `file`, `since` y `until`. Las fechas de recuerdos son **segundos Unix**, con intervalo `[since, until)`. Los eventos de captura de fase 2 usan milisegundos y no se mezclan con estas fechas. `file` compara referencias guardadas normalizando separadores y prefijos `./`, sin resolver ni leer archivos.

`memory_timeline` tiene dos modos: vecinos de `anchor_id`, con `before` y `after` entre 0 y 9, o intervalo con `since`/`until`, límite y cursor. El modo de ancla no admite parámetros de intervalo ni cursor. Una memoria inexistente, de otro proyecto, reemplazada u olvidada produce error; no se convierte en una consulta general. Los resultados son `MemoryHit`, sin cuerpos completos.

El orden del intervalo es `(created_at ASC, id ASC)`. El cursor se vincula a proyecto y filtros y fija un límite de inserciones mediante `rowid`. Para continuar se envían solo `cursor` y, opcionalmente, `limit`; repetir filtros se rechaza. No proporciona un snapshot histórico: los reemplazos y olvidos dejan de aparecer en la vista vigente. La paginación debe continuar sin perder filas cuando se alcance el presupuesto de salida.

`memory_get` conserva `{id}` y añade `{ids:[...]}` para uno a cinco identificadores. Las formas son excluyentes. El acceso conjunto mantiene el orden solicitado, rechaza duplicados y devuelve todos los detalles o un error uniforme si alguno no está disponible en el ámbito. Nunca entrega una respuesta parcial que incluya datos de otro proyecto.

Además de los límites individuales en bytes UTF-8, un recuerdo admite como máximo 7.500 caracteres visibles entre título, texto, referencias de archivos y campos de procedencia, después de su admisión y redacción. Una clave de idempotencia no nula debe contener al menos un carácter distinto de espacios. Si un detalle conjunto supera el presupuesto, se pide seleccionar menos identificadores; no se truncan cuerpos de recuerdos.

## Evidencia de aceptación

| Requisito | Evidencia final |
|---|---|
| MCP y protocolo | [Suite progresiva](phase3-progressive.json) y [regresión de protocolo](phase3-protocol.json): siete públicas, captura app-only, handshake, reconexión, reinitialize rechazado sin perder datos, errores/IDs y recuperación tras frames inválidos. |
| Ámbito y concurrencia | La suite progresiva alterna proyectos A/B en una misma conexión con metadata del host; rechaza argumentos de ámbito, metadatos inválidos y lotes con ID ajeno. Dos escritores, updates en conflicto y forget con lector concurrente. |
| Acceso progresivo | Filtros combinados, índices sin objeto de detalle, anclas válidas/inválidas, cursor con empates, fence de inserciones, actualización y olvido. Siete pruebas SQL específicas y [CLI](phase3-cli.json). |
| Sesiones nuevas | Cuatro conversaciones reales con proveedor local simulado: vacío, A escritora, B lectora y otro proyecto. B recibe search→timeline→get, elige dos IDs y obtiene el texto exacto y la procedencia de A. El nonce no aparece en su contexto inicial ni en los índices. |
| Coste fijo y Code Mode | [Medición](phase3-schema-cost.json): catálogo nativo, peticiones reales sin MCP/con MCP vacío/con plugin, controles estructuralmente iguales al quitar cada componente. Code Mode descubre las siete públicas y ejecuta `memory_search` por MCP, con resultado recibido en la siguiente petición. |
| Regresión | 99 pruebas Rust (28 históricas, 65 de memoria, 6 de integración histórica), formato y Clippy. [Instalación](phase3-package.json), [memoria explícita](phase3-mock.json), [captura](phase3-capture.json), [worker](phase3-worker.json) y [muerte antes de Stop](phase3-abort.json) aprobados con el mismo SHA final. |
| Revisión | P2 de confirmación tras commit corregido y cubierto por ocho escenarios deterministas. [Cierre independiente](phase3-review.json) sin hallazgos materiales pendientes tras contrastar código, hashes y diez informes. |

## Protocolo, límites y estado

El servidor exige `initialize` seguido de `notifications/initialized` antes de herramientas. Permite `ping` antes del handshake. Una segunda inicialización devuelve error y conserva los datos y la conexión. Los errores distinguen JSON inválido (`-32700`), estructura/ID inválido (`-32600`), parámetros de protocolo o herramienta desconocida (`-32602`), método desconocido (`-32601`) y conexión aún no inicializada (`-32002`). La validación de argumentos y los errores del dominio usan `isError=true`, sin devolver contenido parcial ni copiar el texto recibido al error.

| Límite | Valor |
|---|---:|
| Entrada JSON-RPC | 1 MiB |
| ID de petición de texto | 128 bytes UTF-8 |
| Payload de herramienta serializado | 64 KiB |
| Frame completo de respuesta, incluido texto y structuredContent | 256 KiB |
| Página de timeline serializada | 32 KiB |
| Cursor | 2.048 bytes |
| Búsqueda / intervalo | Hasta 20 entradas; 5 por defecto |
| Ventana de ancla | Hasta 9 vecinos a cada lado más el ancla; 2 por defecto |
| Detalle conjunto | De 1 a 5 IDs únicos |

Los presupuestos se comprueban con bytes serializados reales; las escrituras tienen una cota preventiva antes de mutar. El ACK de `save`, `update` y sus replays contiene el registro leído dentro de la transacción. Si otra conexión lo sustituye u olvida después del commit, el ACK sigue confirmando aquella operación y una lectura nueva refleja el estado actual. No se promete revocar una respuesta que ya estaba en curso.

En el paquete, cada llamada usa `sandboxCwd` del host; `save` y `update` exigen además un `threadId` válido para atribuir la escritura. El modo independiente `serve --project` conserva el ámbito fijo. Los argumentos del modelo no pueden cambiarlo.

`memory_status` conserva `status` y añade cola de captura del proyecto, límites, observador deshabilitado y consumo no disponible (`null`, nunca un cero inventado). Los diagnósticos indican expresamente su ámbito de metadatos de la base: códigos, tiempos y transporte saneados, sin prompts, rutas ni contenido de recuerdos. No inicia el worker ni hace inferencia.

## Coste del catálogo observado

Se cuentan representaciones JSON canónicas con `o200k_base`, sin atribuir facturación. La CLI transforma el schema nativo al exponerlo al proveedor; por eso sus tamaños difieren y las restricciones se siguen validando en Rust.

| Representación | Bytes UTF-8 | Tokens o200k_base |
|---|---:|---:|
| Catálogo nativo, siete públicas | 4.893 | 1.238 |
| Componente propio recibido en modo directo | 4.167 | 951 |
| Incremento genérico al conectar MCP vacío | 1.874 | 366 |
| Incremento propio al añadir el plugin sobre MCP vacío | 4.166 | 948 |
| Incremento total de herramientas frente a ningún MCP | 6.040 | 1.314 |
| Componente propio recibido con Code Mode | 6.125 | 1.503 |

Los conteos de componentes aislados y sus diferencias pueden variar por los límites de tokenización del JSON; no son sumas de uso facturado. La suite prueba que quitar las tres herramientas genéricas del control vacío deja exactamente el baseline, y quitar el namespace propio del plugin deja exactamente el control vacío. `capture_event` y Context Mode no aparecen en los catálogos recibidos por el proveedor. Las instrucciones y el cuerpo inicial también se miden, pero contienen rutas e IDs distintos y su diferencia no se presenta como recargo puro.

Code Mode completó discovery y la llamada MCP real en tres peticiones. Su catálogo total fue de 42.224 bytes / 9.735 tokens de representación. En esta configuración no redujo el catálogo propio; no se afirma ahorro.

## Latencia y reproducción

La [muestra final por componentes](phase3-latency.json), con worker detenido, registró PowerShell frío p50/p95 de 565,190/683,345 ms (8 muestras) y MCP nativo de 57,995/67,813 ms (20). El primer RPC fue de 117,510 ms y está incluido. No se miden inferencia, arranque del worker ni tiempo total de conversación.

Se conserva también `target/memory-phase3/hook-latency/result.json`, medido sobre el binario provisional `f3cb7de7…`: p95 caliente 118,780 ms, superior al objetivo de 100 ms. La corrección de ACK no buscó mejorar captura. Esta variación y el tamaño de las muestras impiden garantizar latencia estable; la evaluación de fase 7 mantiene ese trabajo pendiente.

```powershell
.\build.ps1 -Test
```

Requiere Windows, PowerShell ≥7.3, Rust/MSVC ≥1.101, Python ≥3.11 con `py` y Codex CLI en `PATH`. El build detiene la ejecución si falla una herramienta. Las suites progresiva y de coste guardan su evidencia en un directorio nuevo bajo `target/memory-phase3/build-test-*`; se pueden ejecutar por separado con `--artifacts CARPETA_NUEVA`. Las pruebas aíslan `CODEX_HOME`, deshabilitan Context Mode en sus fixtures y usan un proveedor Responses local programado, sin autenticación ni inferencia de modelos. La prueba OpenAI de fase 1 permanece como evidencia histórica del hito manual.

## Línea base y herramientas

Antes de editar se copiaron y verificaron **141 archivos** en `target/memory-baseline/phase2-20261226T133717Z`. SHA-256 del inventario: `c727228239438b55cbfec48ecd45dd95c8755964bbe36450f3d433b8a6191259`. El binario de origen de fase 2 conserva SHA-256 `d764da1db45b84b30cb1c67257f57310bdced2ec0968cb856afe0f9b5cc277ad` y sus informes históricos permanecen separados.

Tres subagentes se encargaron de SQL/modelos, MCP y pruebas. Context Mode 2.2.25 se utilizó por MCP stdio con Node 26.15.1 para indexar y buscar código. Evidencias: `target/memory-phase0/phase3-mcp-baseline.json`, `phase3-access-review.json`, `phase3-mcp-implementation.json` y `phase3-ack-review.json`, todas sin error en index/search. La herramienta está registrada solo en el proyecto; se usó el cliente MCP reproducible porque la conversación abierta no incorpora herramientas nuevas.

El hilo **«cdx-mem — revisión fases 1–3»**, `01a2b1f6-ac7f-7933-94d8-112411c0397e`, pertenece al proyecto `6a8da6ae-7075-45e4-974b-fe5f66a7646d`, con cwd de este repositorio; se confirmó mediante las APIs de proyectos y chats. Se le delegaron los criterios, revisión de código y contraste de evidencias, y se supervisó con mensajes y lecturas de cada resultado. Detectó la carrera commit→lectura posterior: se corrigió también en los replays y se añadieron dos pruebas deterministas con ocho combinaciones de save/update, creación/replay y forget/reemplazo entre commit y ACK. La auditoría de contratos aclaró el límite combinado de 7.500 caracteres y la clave de idempotencia no vacía. El [cierre](phase3-review.json) de solo lectura confirmó **ningún hallazgo material pendiente** contra código y diez informes finales; los ensayos provisionales se conservan separados. El revisor no repitió builds ni pruebas.

## Fuentes del protocolo

El handshake y la negociación siguen el [ciclo de vida MCP 2025-11-25](https://modelcontextprotocol.io/specification/2025-11-25/basic/lifecycle). Los errores de estructura/protocolo se distinguen de los errores de ejecución con `isError` según la [especificación de herramientas](https://modelcontextprotocol.io/specification/2025-11-25/server/tools). La integración local se contrasta con el [MCP de Codex](https://learn.chatgpt.com/docs/extend/mcp) y con la CLI instalada 0.174.0; la versión documentada no sustituye una prueba real del host.

El [plan](plan-memoria-persistente.md) conserva observador, inyección automática y evaluación global en sus fases posteriores. Code Mode está acreditado para discovery y una búsqueda MCP real; no acredita captura automática ni reinyección contextual por esa vía. Escritorio y captura de edición nativa `apply_patch` mantienen sus comprobaciones independientes. El corpus de relevancia sigue sin puntuar y no se ha demostrado ahorro neto de tokens.
