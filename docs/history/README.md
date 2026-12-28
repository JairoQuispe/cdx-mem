# Historial de diseño y validación

Esta carpeta conserva el [plan original](plan-memoria-persistente.md), las fases 0 a 7, sus informes y las evaluaciones de FTS5 y grafo. La [guía técnica](../README.md) enlaza los contratos y ejemplos vigentes de `docs/reference/`.

Los JSON se han trasladado sin modificar sus bytes. Sus rutas originales, versiones, huellas y resultados describen la ejecución histórica; una ruta `docs/memory/` dentro de un informe corresponde a la ubicación anterior de estos mismos archivos. Los enlaces de los documentos Markdown sí siguen la estructura actual.

`config.defaults.json` y `config.schema.json` son documentos de diseño que el runtime no carga. `capabilities.json` es un inventario histórico del entorno. Para configurar el proyecto usa los ejemplos de `docs/reference/` y `.codex/memory.json`.

Los informes enlazan evidencias locales de `target/`. Algunas pruebas de compatibilidad también usan allí paquetes y ejecutables anteriores; no elimines ese directorio completo si necesitas repetirlas.
