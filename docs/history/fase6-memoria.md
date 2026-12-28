# Fase 6 — Empaquetado y ciclo de vida

Estado: **cerrada y revisada para distribución y funcionamiento básico en CLI/escritorio**. El usuario confirmó revisión de hooks y reinicio; se observaron índice y detalle automáticos en la app real. La recuperación sigue siendo léxica, sin acreditar semántica general ni ahorro de tokens.

La entrega 0.6 mantiene el marketplace local, añade runtime inmutable fuera de caché y un gestor de instalación, actualización, retirada y purga. El ciclo de vida incorpora mantenimiento durable, generaciones de clientes y proyectos, bloqueo de resultados antiguos y parada por identidad de proceso y lock. Véase el [contrato](../reference/lifecycle-contract.md).

El paquete final usa Node 22+ para MCP y ocho hooks de comandos, probado con Node 26.15.1; PostToolUse conserva MCP. El núcleo permanece en Rust. `runtime.json` v2 vincula ejecutable y relay precompilado con SHA completos. La CLI PowerShell sigue disponible. Binario: `1a796977652d58f5c40156e75dd9be518c1fcf4dd03e41662c1d6f981cbbf0f6`.

Sobre esta fuente pasaron 183 Rust, protocolo, worker, contexto nativo en diez sesiones, ocho grupos del observador y corpus léxico de 30 consultas. CLI 0.174 y backend 0.180 pasaron nueve grupos cada uno: tres rollback, actualización real 3ce→1a7 con clientes vivos y recuperación sin Node. El apagado natural tardó 75,178/75,227 s, sin forzarlo. Ambas limpiezas dejaron cero procesos propios.

La captura MCP caliente midió 97,208 ms p95; el comando Windows frío, 1.431,813 ms p95 (20/8 muestras). Los 28 eventos se comprobaron en SQLite. El objetivo frío de 750 ms sigue pendiente; la entrega funcional nativa pasó. La recuperación semántica general y el ahorro de tokens no se acreditan.

El snapshot previo verificado contiene 213 archivos: `target/memory-baseline/phase5-20261226T184555Z`, inventario SHA-256 `aa8c747f5f93ce4bab92ea1702c4abd4b8eb9279d3284d5fa1063cf29f017ad6`. Se conserva el ejecutable histórico 0.5 para probar una migración real.

Se utilizaron subagentes y Context Mode 2.2.25 por MCP con Node 26.15.1; en el cierre, sus herramientas nativas indexaron y contrastaron contratos y pruebas. El chat de revisión confirmó CLI/backend, MCP e inyección en la app y cerró el alcance de fase 6 sin hallazgos materiales pendientes. [Revisión y addenda](phase6-review.json).

El paquete final de once archivos quedó congelado y comparado por SHA en `target/memory-phase6/final-1a796977/package`. Su inventario verificado tiene SHA-256 `fe191196bd249f000ca95846e9f9a9f23cdcdddadb33ba9715d44d3762c05943`.

Los relays de Node y PowerShell pasaron 900.000 bytes UTF-8, stderr, argumentos, exit37 y caché retirada con el proceso vivo. Formato y Clippy también pasaron. Se corrigieron la colisión PowerShell de `Db` mediante `-DatabasePath`, la comparación parcial del inventario de rollback y el arranque tardío de hooks/MCP. El escritorio conserva comprobación propia. [Validación](phase6-validation.json), [matriz CLI](phase6-cli-lifecycle.json).

La app real ChatGPT 26.1218.6710.0/backend `0.180.0-alpha.5.1` pasó instalación, actualización, preparación asistida y desinstalación mediante su API oficial, reinstalación y persistencia entre dos chats nuevos. B recibió solo el título, recuperó el valor guardado por A y lo olvidó; SQLite confirma contenido y procedencia borrados, con tombstone antirreplay. [Prueba de aplicación](../../target/memory-phase6/desktop-real-profile/app-persistence-proof.json).

El paquete queda instalado y habilitado. El cierre posterior al reinicio está en [la prueba de inyección](../../target/memory-phase6/desktop-injection-final/result.json): un chat nuevo reprodujo un título con nonce no incluido en su petición, sin herramientas, y su ledger registra `SessionStart(startup)`/`detail=0`. La respuesta humana a una pregunta interactiva disparó `UserPromptSubmit` en este chat; llegó el bloque `cdx-mem-context` de detalle con proyecto, recuerdo, revisión, época 2 y timestamp coincidentes con `detail=1` en SQLite. Este detalle se observó en la entrada real del agente y no fue una prueba ciega ni una captura HTTP del proveedor. Las dos fixtures se olvidaron, borrando contenido y procedencia.

Las APIs de chats envían delegaciones `toolOutput` con `input:[]`: sus preguntas no disparan `UserPromptSubmit` y no sustituyen el compositor humano. No se automatizó la UI, no se modificó la confianza y no se ejecutó compactación en la app; su evidencia CLI previa conserva esa etiqueta. El reinicio procede de la confirmación del usuario y de la sesión `resume` observada. [Comprobación manual completada y límites](phase6-desktop-manual.md).
