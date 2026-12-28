# Fase 0 de memoria: línea base y contratos

Fecha: 26 de diciembre de 2026. Alcance implementado en esta fase: snapshot, contratos y corpus, diagnóstico y uso real de Context Mode. Las pruebas del núcleo de memoria se registran por separado; no se afirma que la captura automática o el observador estén completos.

## Línea base inicial

La copia anterior al producto de memoria se retiró junto con el plugin antiguo. Los snapshots posteriores conservan los componentes de memoria; sus inventarios históricos describen el estado original y no sirven para restaurar los componentes retirados.

## Contratos y umbrales

[Contratos JSON](../reference/contracts.schema.json) alineados con `src/memory/model.rs`: tipos `decision`, `constraint`, `solution`, `finding`, `pending`; objetos `SaveInput`, `SourceInput`, `Memory` y `SearchHit`. La memoria conserva origen, revisión y relación de reemplazo. El ámbito no es un parámetro libre de las herramientas. `SourceInput` usa campos opcionales y admite `null`.

La [configuración de diseño](config.defaults.json) fija memoria local por raíz canónica, worktrees aislados y base nueva `memory.sqlite3`. El [corpus](../../tests/fixtures/retrieval-corpus.json) congela 20 recuerdos y 30 consultas. Umbrales antes de medir: recall@5 ≥80%, precisión del contexto inyectado ≥80%, captura caliente p95 ≤100 ms y arranque en frío p95 ≤750 ms. Los presupuestos de diseño son 1200/600/2500 tokens para inicio/prompt/detalles. Todavía no son resultados ni configuración cargada por el binario.

## Capacidades comprobadas y límites

Host: Windows, Codex CLI **0.174.0**, Python **3.15.2**, SQLite de Python **3.53.4**. `codex features list` reportó `hooks` y `plugins` estables y habilitados. Una tabla FTS5 en memoria y una búsqueda MATCH funcionaron en Python. Después, la integración principal confirmó FTS5 en `rusqlite` bundled dentro de sus 47 pruebas aprobadas del núcleo nuevo; ambas evidencias se distinguen en la matriz.

La CLI generó 487 archivos de schema experimental de app-server. Están presentes `ephemeral`, `instructionSources`, `mcpServerStatus/list`, `thread/start` y `turn/start`. [Resumen](../../target/memory-phase0/app-server-capabilities.json). No se inició inferencia ni se alteró autenticación: la presencia del protocolo no acredita aislamiento efectivo. La [matriz](capabilities.json) conserva como pendientes las pruebas del paquete nuevo en escritorio, Code Mode, subagentes, compactación y entrega automática de contexto.

Los [hooks oficiales de Codex](https://learn.chatgpt.com/docs/hooks) admiten comandos y herramientas MCP; un SessionStart puede ocurrir antes de que MCP esté listo. Por ello no se presupone que un hook MCP de inicio pueda depender de un servidor recién arrancado. La [documentación de paquetes](https://developers.openai.com/plugins/build/plugins) describe plugins locales y revisión de confianza de hooks. La CLI real debe confirmar el comportamiento de cada paquete instalado.

## Context Mode utilizado

La sesión inicialmente no tenía herramientas Context Mode expuestas, comando `context-mode`, paquete global ni servidor registrado. Existía únicamente el directorio de datos `~/.context-mode`. Se verificó el origen oficial [mksglu/context-mode](https://github.com/mksglu/context-mode), versión npm **2.2.25**, requisito Node **≥24.15.0** e integridad del paquete. El Node global inicial era **24.11.1**, por lo que se instaló un runtime reversible en `target/context-mode-runtime`: paquete oficial y Node portable **24.15.0**. No se instaló otro proveedor.

Se ejecutó un cliente local JSON-RPC por stdio: initialize con protocolo `2025-11-25`, tools/list, ctx_index y ctx_search. Se indexaron el contrato (4 chunks) y `src/store.rs` (30 chunks); la búsqueda recuperó campos del contrato y `PRAGMA journal_mode=WAL`. [Evidencia inicial](../../target/memory-phase0/context-mode-evidence.json).

Después de que el usuario actualizó Node, se comprobó **Node global 26.15.1** en `C:/Program Files/nodejs/node.exe` y npm **11.21.3**. Sin reinstalar el paquete, se repitió MCP con ese ejecutable: se indexó `src/memory/model.rs` (17 chunks) y se recuperaron `SourceInput` y `SaveInput`. Las cuatro llamadas de indexación/búsqueda terminaron con `isError=false`. [Evidencia con Node actualizado](../../target/memory-phase0/context-mode-node-updated-global.json), [transcripción](../../target/memory-phase0/context-mode-transcript.json) y [cliente reutilizable](../../scripts/dev/context-mode-client.py).

Los datos de esta prueba y CODEX_HOME se aislaron en `target/context-mode-runtime`. Se añadió después un registro MCP **solo de proyecto** en `.codex/config.toml`; `codex mcp list` muestra `context_mode` habilitado. No se cambiaron Node, configuración global ni hooks. El [script de instalación reproducible](../../scripts/dev/setup-context-mode.ps1) verifica origen e integridad npm, reconstruye el runtime local y conserva otros bloques de configuración. Sus herramientas se cargan al abrir una conversación nueva en este proyecto. La [evidencia de registro](../../target/memory-phase0/context-mode-project-registration.json) muestra únicamente nombres y estado, sin variables de entorno.

El paquete usa licencia Elastic-2.0; se utiliza como herramienta de desarrollo local, sin copiar su código ni incluirlo en el producto `cdx-mem`. La [guía de contratos](../README.md) explica cómo repetir las consultas de revisión.

## Referencias fijadas

- Claude-Mem: [commit f84429d](https://github.com/thedotmack/claude-mem/commit/f84429dbf537040e98ea6d906b67a925ec8e444c), observado 26/12/2026. Su [ciclo de vida](https://github.com/thedotmack/claude-mem/blob/f84429dbf537040e98ea6d906b67a925ec8e444c/docs/architecture/observer-lifecycle.md) usa cola viva acotada: no se atribuye a él nuestra futura cola durable.
- Context Mode: [commit 8733ce4](https://github.com/mksglu/context-mode/commit/8733ce4b1bdbecb422049979792a51c7014f6b23), paquete npm 2.2.25, integridad `sha512-a8lO+69zUDNNSV9nBNj2MJxJFdOmORTiBVyTzNKt6LHf8C6/Y3ILuSo7eKNHZ4eNTryTCGcSUVR2/jczmpXmjA==`.
- [Búsqueda progresiva de referencia](https://github.com/thedotmack/claude-mem/blob/f84429dbf537040e98ea6d906b67a925ec8e444c/docs/public/architecture/search-architecture.mdx): el tamaño relativo de un índice no demuestra ahorro total. Medir también observador, reintentos y tiempo.
