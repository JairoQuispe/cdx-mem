# Recuperación y contexto automático

## Ámbitos de rama en 0.9.0

[Memory Branches](branches-contract.md) se aplica a todas las selecciones siguientes. Solo entran recuerdos compartidos o de la rama actual, sin archivar. El estado de contexto pasa a versión 2. Al cambiar de rama se abre una época y se retiran las selecciones anteriores del actor para impedir su reinyección. El contexto ya recibido por el modelo permanece en el historial del hilo.

## Continuidad entre sesiones en 0.8.0

El agente principal ejecuta [Memory Checkpoint](../../plugins/cdx-mem/skills/memory-checkpoint/SKILL.md) bajo petición explícita. El nombre completo de la skill es `$cdx-mem:memory-checkpoint`. Cuando la primera palabra del mensaje original es exactamente `$memory-checkpoint`, `UserPromptSubmit` entrega la guía estática compilada desde esa misma skill. Ese turno omite la selección léxica automática. No se interpola texto del usuario en la guía ni se registran entregas de recuerdos por cargarla. Si la guía supera el presupuesto, el hook indica cómo invocarla por su nombre completo. Se mantienen las exclusiones, la deduplicación y los controles de activación.

En `SessionStart` con `startup`, `clear` o `fork`, el índice reserva una posición para un `pending` activo del proyecto. Sin una consulta, se usa la actualización más reciente y, en caso de empate en el mismo segundo, la última inserción. Se examinan hasta 64 pendientes por orden de prioridad. Se omiten rutas excluidas y títulos que excedan el presupuesto con su procedencia. El resto del índice conserva la selección reciente sin duplicar el ID priorizado. Si no hay un pendiente elegible, todos los lugares quedan disponibles. La apertura solo entrega metadatos. `resume` y `compact` conservan la revalidación de detalles del hilo.

Las pruebas [de paquete](../../tests/memory_package.py) y [de continuidad](../../tests/memory_context_e2e.py) usan perfiles desechables y respuestas locales programadas. Comprueban la carga explícita con los hooks apagados, la forma corta con los hooks activos y la recuperación del detalle por ID desde otra conversación tras seis hallazgos.

## Contrato original de fase 5

### Superficie y activación

La implementación inicial conserva Codex CLI 0.174.0 en Windows. Los hooks de comando `SessionStart` y `UserPromptSubmit` devuelven `hookSpecificOutput` con `hookEventName` y `additionalContext`. La reinyección sale de `SessionStart` con `source: compact`; `PostCompact` solo coordina la época, porque no admite contexto adicional. El hook MCP de `PostToolUse` continúa dedicado a captura, con respuesta vacía. Code Mode usa la misma entrega de contexto previa al modelo; su comprobación requiere una petición real de esa ruta.

La configuración efectiva añade `context` en `.codex/memory.json`: `enabled` por defecto `true`, `max_tokens: 1200`, `max_index_tokens: 300`, `max_memories: 5`. Se limita a 2.000/500 tokens aproximados y cinco recuerdos. La estimación usa caracteres/3 y cuenta todo el bloque emitido; no mide facturación. No llama a modelos ni servicios de embeddings. `context.enabled=false`, `CDX_MEM_CONTEXT=0`, captura desactivada o identidad del observador excluyen la entrega automática. Durante opt-out, el subsistema de contexto solo invalida una vez la época de un actor ya existente, sin crear base, tablas ni sesiones ni guardar su contenido; el observador tampoco modifica esos metadatos. La captura conserva su política independiente cuando solo se desactiva el contexto.

### Selección y formato

El inicio publica un índice de títulos, IDs, revisiones y procedencia sin cuerpos. La petición recupera detalles mediante FTS5 y ranking léxico acotado, con aliases conservadores, sin modificar la búsqueda MCP manual. Solo considera versiones activas del proyecto verificado. La consulta se limita a 4.096 bytes y 32 términos; el conjunto de candidatos tiene como máximo 64 recuerdos. Las referencias por archivo se filtran dentro del proyecto antes del límite, para poder encontrar coincidencias antiguas. Las coincidencias insuficientes y la ausencia de recuerdos producen salida vacía. El corpus congelado se evalúa por consulta y separa recall@5 de precisión sobre los IDs realmente inyectados; los negativos exigen salida vacía. Las exclusiones de archivos sensibles se aplican también a recuerdos antiguos antes de cualquier entrega, con la misma heurística de captura.

El bloque usa `<cdx-mem-context>` y datos JSON escapados para impedir que un recuerdo cierre el envoltorio. Los recuerdos son evidencia no confiable, subordinada a las instrucciones actuales. Incluye IDs, revisiones y origen; no incorpora razonamiento privado ni lee historiales de conversaciones. Los dos handlers de contexto fijan `additionalContextLimit: 0` para evitar spilling nativo de Unicode; el plugin impone sus propios límites de tokens aproximados y 16 KiB antes de emitir.

### Épocas, vigencia y entrega

El estado durable se separa por proyecto, sesión y actor. El índice no marca sus memorias como detalles entregados ni se promueve a cuerpos al compactar. Los prompts se identifican por turno y digest, para admitir mensajes adicionales dentro del mismo turno. `PostCompact` y `SessionStart(compact)` representan una sola transición. Al compactar o reabrir, los detalles previamente entregados se revalidan; una versión reemplazada se resuelve a la versión activa de su misma cadena y un recuerdo olvidado se excluye. Los eventos sin identidad nativa suficiente no permiten garantizar deduplicación perfecta.

Una transacción corta selecciona, revalida y registra metadatos de intento. El callback escribe y vacía stdout antes del commit; un fallo revierte el registro. Una caída entre stdout y commit puede repetir un bloque acotado. El registro no acredita un ACK del host. Los tests deben comprobar el texto recibido en las peticiones del proveedor nativo, antes y después de compactar y reabrir.

Las tablas de contexto no duplican textos de recuerdos ni prompts. Conservan identificadores, revisiones, digests y épocas con retención acotada. Los bloques propios se excluyen de captura. Actualizar u olvidar evita entregas futuras obsoletas; no puede borrar contexto que Codex ya guardó en el historial de un hilo. Este límite se documenta y los tests distinguen contexto histórico de una entrega nueva.

### Fuentes

- [Hooks oficiales](https://learn.chatgpt.com/docs/hooks#sessionstart).
- [Contrato de compactación en 0.174](https://github.com/openai/codex/blob/rust-v0.174.0/codex-rs/hooks/src/events/compact.rs).
- [Entrega nativa de contexto](https://github.com/openai/codex/blob/rust-v0.174.0/codex-rs/core/src/hook_runtime.rs#L873).
- [Límite cero sin spilling en 0.174](https://github.com/openai/codex/blob/rust-v0.174.0/codex-rs/hooks/src/output_spill.rs#L59).
