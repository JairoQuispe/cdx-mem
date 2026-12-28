# Primer hito: una decisión entre conversaciones de Codex

Estado: **primer hito comprobado**. Una conversación nueva de Codex recuperó exactamente una decisión guardada por otra conversación ya terminada, con el proveedor OpenAI seleccionado y sin simular sus respuestas.

## Implementación

El ejecutable `cdx-mem 0.1.0` reutiliza las dependencias Rust, SQLite y el patrón de transporte JSON-RPC acotado del proyecto. [Código del núcleo](../../src/memory/mod.rs), [CLI](../../src/main.rs) y [MCP](../../src/mcp.rs).

- SQLite independiente, migración transaccional, WAL/FULL, búsqueda FTS5 y límites de entrada/salida.
- Guardado explícito, búsqueda, detalle, corrección con nuevas versiones, olvido de toda la cadena y estado del proyecto.
- Procedencia y claves idempotentes. Codex impone el ID de la sesión escritora desde `_meta.threadId`, aunque el argumento intente declarar otro. La evidencia textual aportada por el llamador sigue siendo una fuente declarada.
- El olvido elimina contenido y fuentes recuperables, actualiza FTS y mantiene tombstones para impedir que un reenvío regenere el recuerdo. La respuesta indica si un lector mantiene pendiente la limpieza física de WAL.
- Identidad de directorio Windows mediante volumen y `FILE_ID_128`, con raíces Git y worktrees separados. Se probó un directorio temporal realmente sensible a mayúsculas: `Repo` y `repo` permanecieron separados. Un renombrado conserva la identidad; un directorio distinto en la ruta antigua no la hereda.

## Paquete y proyecto correcto

El [paquete](../../plugins/cdx-mem/.codex-plugin/plugin.json) distribuye seis herramientas MCP y una skill de gestión. Se compila con [build.ps1](../../build.ps1) y se instala desde el marketplace del repositorio. El README contiene los comandos.

La CLI 0.174.0 no expande `${PLUGIN_ROOT}` en `command` del formato legacy. Una instalación aislada detectó ese fallo antes de ejecutar el modelo. El paquete utiliza `cmd.exe`, una ruta relativa del ejecutable y `cwd` del propio paquete. Para separar esa carpeta del proyecto del usuario anuncia la extensión `codex/sandbox-state` y exige `sandboxCwd` del host en cada llamada. Si falta, devuelve error; nunca utiliza la caché como proyecto alternativo.

La prueba de instalación conserva el `.mcp.json` del paquete sin inyectar servidores por argumentos. Usa cuatro conversaciones nuevas y una sola base: control vacío, guardar, recuperar y consultar desde otro proyecto. Verifica un recuerdo en A, cero en B y cero en la carpeta de caché. [Prueba](../../tests/memory_package.py) y [resultado local](../../target/memory-phase1/package/verified/result.json).

Referencias del comportamiento del host: [test oficial de sandbox metadata](https://github.com/openai/codex/blob/rust-v0.174.0/codex-rs/app-server/tests/suite/v2/mcp_tool.rs) y [contrato de la extensión](https://github.com/openai/codex/blob/rust-v0.174.0/codex-rs/codex-mcp/src/sandbox_metadata.rs). El soporte de otros clientes debe verificarse; los URI de proyecto admitidos son locales, sin autoridades remotas/UNC.

## Evidencia de validación

| Comprobación | Resultado y alcance |
|---|---|
| Rust | 53 pruebas aprobadas: 28 del código anterior, 19 del binario de memoria y 6 de integración histórica. |
| Formato y Clippy | `cargo fmt --all` y `cargo clippy --locked --release --all-targets -- -D warnings` sin errores. |
| Protocolo real | Guardar, cerrar, reabrir, buscar/leer, corregir, olvidar, no resucitar, aislar proyectos y rechazar entradas inválidas. Procedencia contradictoria resuelta a favor del host. |
| Codex con proveedor simulado | Tres conversaciones nuevas: vacío, A y B. El resultado real de MCP llega al proveedor local; B no contiene la respuesta antes de consultar. No consume cuota de modelos. |
| Paquete instalado | Cuatro conversaciones con proveedor simulado y configuración instalada real. Misma base, proyectos aislados y SHA del ejecutable instalado coincidente. |
| Codex con proveedor OpenAI seleccionado | Tres conversaciones nuevas y prueba final aprobada: control vacío, guardado A y recuperación B. Texto final exacto y resultado MCP exitoso coincidentes en ID, contenido y sesión de origen. |

Reportes conservados: [protocolo](milestone-protocol.json), [simulado](milestone-mock.json), [instalación](milestone-package.json) y [Codex live](milestone-live.json). Las trazas completas locales permanecen en `target/memory-phase1/`. Los fixtures son sintéticos y no contienen credenciales del usuario. Los ensayos preliminares se conservaron separados de los resultados finales.

La prueba live final guardó `mem_04f3800250fef530f1f85e555981452e` en la conversación A `01a2b210-60c4-7110-b1e3-3a0119c55aba` y la recuperó en B `01a2b210-bb92-7740-a897-773ae7fd8d66`. El control vacío utilizó `01a2b210-0808-7d31-901c-5e959e6091b7`. La decisión contiene un comprobante aleatorio que no aparece en la petición de B; B devolvió el texto completo exacto después de consultar MCP. A terminó antes de que B empezase.

El binario validado por protocolo y paquete tiene SHA-256 `b208a572a90262d72b9ea54cb58d49da825b96cd6023d19450cd6456d616ecfa`.

## Repetir la comprobación

```powershell
.\build.ps1 -Test
py -3 -B tests\memory_package.py
```

La comprobación con proveedor real es una operación separada que consume cuota:

```powershell
py -3 -B tests\memory_e2e.py --live --artifacts target\memory-phase1\nuevo-ensayo --output target\memory-phase1\nuevo-resultado.json
```

`--artifacts` debe señalar un directorio nuevo. El ensayo crea su propio proyecto Git y excluye Context Mode para mantener el catálogo de herramientas aislado. Conserva las tres trazas JSONL, la base sintética y el informe. A y B tienen IDs de conversación diferentes; A termina antes de iniciar B. La petición de B no incluye la decisión ni su comprobante aleatorio.

En modo live, el script selecciona `model_provider=openai` sin imponer un modelo. Exige el texto final exacto y un resultado `memory_get` exitoso, decodificado y coincidente en ID, texto y sesión de origen. Registra por separado la selección del proveedor y la identidad observable; si la CLI no expone el modelo efectivo se conserva como desconocido. No se inspecciona el cuerpo TLS enviado al proveedor real.

## Alcance y siguientes fases

Este hito es memoria manual persistente en Codex CLI. La captura automática, el worker durable, el observador, la inyección tras compactación, la línea temporal y la validación en escritorio siguen pendientes en el [plan](plan-memoria-persistente.md). No se ha demostrado ahorro neto de tokens ni puntuado todavía el corpus de recuperación.

Los IDs iniciales de Windows que usaban rutas convertidas a minúsculas se sustituyeron durante desarrollo por un dominio v2 de identidad de directorio. Las bases sintéticas de ensayos anteriores se conservan con sus binarios/hashes; no se aplica una migración silenciosa de identidades.
