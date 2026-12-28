# Validación de la memoria híbrida 0.7.0

Validación local del 27 de diciembre de 2026. El paquete y el ejecutable de esta
ejecución son 0.7.0, con memoria SQLite schema 4, worker 2 y contexto 1.

SHA-256 del ejecutable final:
`5c5736b4cf1de9c47abda8566b54079b4e582ade9a42a5fda5785e4153ffbe69`.

## Resultado

| Comprobación | Resultado |
|---|---|
| Formato Rust y Clippy con warnings como errores | Correctos |
| Ocho pruebas unitarias del grafo | Pasan |
| Nueva prueba MCP de búsqueda híbrida y validación de argumentos | Pasa |
| Nueva prueba de clientes anteriores, generaciones y mantenimiento | Pasa |
| Prueba real del grafo por MCP y CLI | Pasa, doce comprobaciones |
| Protocolo MCP existente con el ejecutable final | Pasa |
| Acceso progresivo dentro de Codex CLI 0.174.0 | Pasa, ocho herramientas públicas |
| Contexto automático, compactación, reapertura y olvido | Pasa |
| Transportes PowerShell y Node, 900.000 bytes y caché retirada con procesos propios vivos | Pasan |
| Empaquetado desde fuentes sin `bin` anterior, con el ejecutable final | Pasa por Node y PowerShell |

Las pruebas de Codex usan un proveedor local con respuestas programadas. No se
llama a modelos ni se consume cuota. Las bases y perfiles son temporales; no se
actualizó la instalación activa ni se migró la base real del usuario.

## Alcance comprobado

La prueba nativa mantiene las coincidencias FTS5 y recupera vecinos sin coincidencia
léxica mediante archivos normalizados, conceptos y una dependencia explícita.
Comprueba caminos de dos pasos, persistencia entre procesos y que los datos de
otro proyecto con las mismas etiquetas no aparezcan ni cambien.

Los errores de etiquetas, cardinalidad y destinos de otro proyecto no dejan
escrituras parciales. Una relación sigue la versión vigente de su destino. Olvidar
la cadena elimina conexiones entrantes, salientes y etiquetas huérfanas.

Las pruebas unitarias adicionales verifican trabajo acotado en ciclos densos,
fingerprints anteriores con campos de grafo vacíos, exclusión de marcadores de
redacción y rechazo de credenciales antes de normalizar mayúsculas. El backfill
de archivos se prueba con commit y reapertura, y con rollback de DDL ante datos
inválidos. La función de limpieza del grafo utilizada por la purga se prueba en
una transacción, conservando las etiquetas del otro proyecto.

Se comprueba por separado que la migración bloquee clientes vivos de otro
ejecutable en la generación actual y que respete las cercas de generaciones y
mantenimiento. La implementación revalida los clientes dentro de la transacción
de migración. El normalizador de captura excluye también `memory_related`, tanto
con su nombre simple como con nombres de espacio, para impedir realimentación.

## Suite completa y condición de entorno

Antes de editar se ejecutaron 172 pruebas: 162 pasaron y diez fallaron. La ejecución
final contiene 182 pruebas: 172 pasan y fallan exactamente las mismas diez, sin
fallos nuevos. Los diez tests añadidos pasan.

Nueve fallos devuelven la protección `Close unverified legacy memory clients
before migration or purge`. El otro espera un bloqueo del worker, pero esa misma
protección se activa antes. Existen clientes de versiones anteriores abiertos,
ajenos a las bases temporales de esas pruebas. No se cerraron ni se eludió la
protección para obtener una suite verde.

Por ello, **la suite completa no está aprobada**. La validación completa de esos
casos de mantenimiento global requiere cerrar los clientes antiguos y volver a
ejecutarla. La prueba aislada de la limpieza del grafo no se presenta como una
ejecución completa de la purga a través del gestor.

## Evidencias locales

- [Pruebas unitarias completas](../../target/memory-hybrid/unit-tests-final.log).
- [MCP y CLI del grafo, ejecutable final](../../target/memory-hybrid/native-e2e-final/result.json).
- [Protocolo MCP final](../../target/memory-hybrid/protocol-final.json).
- [Paquete instalado en un perfil aislado de Codex](../../target/memory-hybrid/progressive-final/result.json).
- [Contexto automático con compactación y reapertura](../../target/memory-hybrid/context-final/result.json).
- [Empaquetado sin salida anterior](../../target/memory-hybrid/cold-build-final/result.json).
- [Metadata del paquete final](../../plugins/cdx-mem/bin/runtime.json).

Los archivos de `target/` y los binarios son salidas locales regenerables. Los
launchers fuente se conservan en `scripts/memory/`; la construcción genera sus
copias con la versión y hashes correctos.

## Límites

No se ha medido calidad semántica, extracción con IA, coste de modelos ni el
rendimiento de esta implementación en producción. Los resultados de la
[comparación experimental](fts5-graph-comparison.md) corresponden a otro ensayo.
No se ha validado esta versión en la interfaz gráfica de escritorio.

El [contrato del grafo](../reference/graph-contract.md) describe campos, límites, actualización
completa, caminos y migración. Los hooks mantienen su selección léxica; la
expansión del grafo se ofrece en las consultas explícitas.
