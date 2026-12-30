# Instalación real de 0.10.0 y validación en Codex

Completada el 30 de diciembre de 2026 en este host Windows, con zona horaria America/Lima y autorización explícita del usuario. Esta comprobación sucede después del [cierre del candidato](codebase-intelligence-fixes-0.10.0.md). La publicación externa sigue fuera de este trabajo.

## Instalación y datos

Se ejecutó `manage-memory.ps1 -Action Update` sobre `cdx-mem@alias-local`, conservando la base anterior bajo `C:/Users/Jairo/.codex/memory/codex-memory/memory.sqlite3`. El registro previo apuntaba al runtime 0.8.0. La base ya tenía `user_version=6` antes de actualizar, por lo que este ensayo no acredita una migración real desde esquema 4 o 5.

El runtime instalado es `0.10.0-fb050b6d558d465b`, con SHA256 `fb050b6d558d465b0167bbdf80b4ae37d35a85207e828db800403a6cdc14e4ac`, idéntico al candidato validado. El gestor confirmó activación, generación 21, compatibilidad y restauración del estado previo del worker. La CLI que acompaña a la app, `0.180.0-alpha.5.1`, reconoció el plugin 0.10.0 instalado y habilitado.

Antes de actualizar se creó una copia consistente mediante la API de backup de SQLite. Los hashes de cinco tablas confirmaron después que no cambiaron sus filas, identificadores, contenido ni estados. Se conservaron 18 registros de memoria, un origen, cuatro entidades y cuatro membresías del grafo. No se reactivaron recuerdos olvidados. Pasaron `integrity_check` y `foreign_key_check`.

La copia y la evidencia privada permanecen bajo `C:/Users/Jairo/.codex/memory/cdx-mem/management/host-install-0.10.0-14d5598b12824f6bb8c63a9efb17779c`. El backup del paquete del gestor está bajo `management/transactions/484d8cb1ed3340b8a33ace0d02491870`. El backup del paquete no sustituye la copia de la base.

## Conexión y prueba en la app

El usuario confirmó la revisión nativa de los hooks y autorizó abrir la conversación **Validación instalada — cdx-mem 0.10.0**, ID `01a2c586-ba8e-7f70-a6bd-0446e321c094`. Se creó mediante las herramientas oficiales de la app en el mismo proyecto. Dos turnos completaron nueve llamadas MCP reales sin error.

| Comprobación | Resultado |
|---|---|
| `memory_status` desde la conversación nueva | PASS. Memoria 6, contexto 2 y observador desactivado. |
| Lectura de un recuerdo existente con `memory_get` | PASS. ID y revisión recibidos, sin copiar título ni texto al informe. |
| `memory_search` | PASS. La consulta `0.10.0` devolvió cero resultados, sin error. |
| `memory_code status` | PASS. Índice listo, 208 archivos y 2.333 símbolos, sin error de índice. |
| `memory_code context` | PASS. `WorkerLaunchFence` localizó `src/memory/lifecycle.rs`, sin analizar archivos durante la consulta. |
| `memory_code impact` | PASS. Encontró `run_for_launch` y un llamador. La respuesta indicó `truncated=true`. |
| Captura de la conversación de prueba | PASS. Un `SessionStart` y dos `Stop` registrados en SQLite. |
| Reconexión de este hilo principal | PASS. Sus herramientas MCP volvieron a responder a `memory_status` y `memory_code context`. |

El índice se construyó explícitamente por CLI antes de las consultas de la app. Se enumeraron 209 archivos, se publicaron 208 y se analizaron 33 archivos Rust. Esta comprobación de instalación no vuelve a medir el rendimiento de indexación ni los percentiles de la evaluación del candidato.

El diagnóstico conserva 172 fallos históricos, con último timestamp `1798455710004`. Los contadores antes y después de la prueba fueron iguales. No se limpiaron ni se presentaron como fallos nuevos. El worker quedó activo con identidad de proceso y versión 0.10.0 verificadas. El observador permaneció desactivado.

## Checklist

- [x] Copia consistente de SQLite antes de la actualización.
- [x] Actualización asistida, runtime y paquete con el SHA validado.
- [x] Plugin instalado y habilitado reconocido por la CLI de la app.
- [x] Integridad y conservación de los registros y del grafo original.
- [x] Hooks revisados por el usuario.
- [x] Conversación nueva de la app con llamadas MCP reales.
- [x] Lectura de memoria y consultas de contexto e impacto.
- [x] Eventos de sesión capturados y cero incremento de fallos de diagnóstico.
- [x] MCP reconectado también en el hilo principal.

La evidencia agregada `app-validation-final.json` tiene SHA256 `f0b471eec953fd5ba439028149d3710a63bd5557d607b9a1022ae1a538ce981e`. No incluye cuerpos de recuerdos ni razonamiento privado. Los ensayos anteriores y sus resultados de transporte cerrado permanecen conservados como históricos.

No se inspeccionaron píxeles de la interfaz ni se probó compactación de escritorio. La conversación delegada no acredita un flujo humano de `UserPromptSubmit` ni todas las pistas automáticas. El límite del grafo impide interpretar el resultado de impacto como una lista exhaustiva de consumidores.
