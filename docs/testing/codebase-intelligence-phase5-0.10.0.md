# Cierre de Fase 5 · Codebase Intelligence 0.10.0

La omisión observada en este cierre fue investigada y corregida después: [admisión atómica y regresión roja/verde](codebase-intelligence-phase5-admission-fix-0.10.0.md). Ese informe contiene el candidato corregido y su revalidación; los resultados iniciales se conservan a continuación.

La Fase 5 del [plan](../plan-codebase-intelligence-0.10.0.md) entrega hasta tres pistas de código al enviar una tarea. Los recuerdos conservan prioridad y comparten con las pistas y el envoltorio el presupuesto predeterminado de 1.200 tokens aproximados, configurable hasta 2.000. El índice inicial conserva su presupuesto predeterminado de 300 y `$memory-checkpoint` mantiene precedencia.

Las pistas se seleccionan del snapshot local listo y vigente. Una coincidencia exacta o un recuerdo vigente puede acreditar una ruta; el símbolo se informa cuando tiene evidencia propia y queda en `null` si solo se acredita el archivo. Las pistas no se guardan para reinyectarlas al compactar o reanudar. El guard SQLite limita la consulta automática a 50 ms o 100.000 instrucciones, comprobados cada 1.000 instrucciones; al interrumpirse conserva la transacción de recuerdos y omite pistas.

`codebase.enabled` está activo por defecto en repositorios Git. Desactivarlo detiene el índice y sus entregas, conservando la memoria. El parser admite el bloque sin `capture`. Los automatismos respetan captura, contexto, exclusiones, aislamiento del observador y generaciones de proyecto. Un trabajo desactivado antes de su claim deja pasar a otros proyectos. El [contrato](../reference/context-contract.md#pistas-de-código-en-0100), el [esquema](../reference/context.schema.json) y el [ejemplo](../reference/context.config.example.json) describen la configuración.

## Candidato inicial comprobado

- Binario y paquete: `a54c1c4148193b3a157c79428d5afe46a0ad5af52e2fa843f2c140a53c8f06cd`.
- Versión 0.10.0; memoria 6, contexto 2, worker 2 y relay ABI 1.
- [Manifiesto de 43 archivos de fuente y arneses](../../../codebase-intelligence-evidence/phase5-0.10.0/candidate-source-3.json).
- Perfiles y repositorios desechables; Codex CLI 0.174.0 y proveedor Responses local con respuestas programadas. Sin consumo de modelos reales.

## Validación

| Comprobación | Resultado y evidencia |
|---|---|
| Rust, todos los targets | 275 pruebas más una del ejemplo; exit 0. [Log](../../../codebase-intelligence-evidence/phase5-0.10.0/rust-test-5.log). |
| Formato, Clippy y paquete | `cargo fmt -- --check`, Clippy release con `-D warnings`, compilación release y empaquetado: exit 0. [Clippy](../../../codebase-intelligence-evidence/phase5-0.10.0/clippy-2.log), [paquete](../../../codebase-intelligence-evidence/phase5-0.10.0/package-2.log). |
| CLI/MCP existentes | 84 comprobaciones: índice 15, impacto 33 y contexto 36; tres exits 0. [Resumen y limpieza](../../../codebase-intelligence-evidence/phase5-0.10.0/core-regression-summary-2.json). |
| Regresión incremental pequeña | 40 comprobaciones: 64 archivos, controles y rama sin commit. Sin cambios: 0 lecturas/0 análisis; tres editados: 3/3. Exit 0. [Prueba y límites](../../../codebase-intelligence-evidence/phase5-0.10.0/incremental-64-4-proof.json). |
| Contexto nativo | 31 conversaciones, 39 peticiones reales recibidas por el proveedor simulado y 21 comprobaciones de código; exit 0. [Resumen](../../../codebase-intelligence-evidence/phase5-0.10.0/native-context-3.summary.json), [auditoría con punteros a payloads](../../../codebase-intelligence-evidence/phase5-0.10.0/audit-native-3.json). |
| Arnés y configuración | Siete autocomprobaciones; JSON y referencias locales de los esquemas válidos, defaults del ejemplo verificados. [Arnés](../../../codebase-intelligence-evidence/phase5-0.10.0/harness-self-check-final.json), [configuración](../../../codebase-intelligence-evidence/phase5-0.10.0/configuration-checks.json). |

Las pruebas Rust cubren abstención, prioridad de evidencia, olvido, nombres como `a::retry_backoff`, rutas externas, atribución de símbolos, interrupción sin perder la transacción y desactivación antes y durante publicación. La [revisión estática independiente](../../../codebase-intelligence-evidence/phase5-0.10.0/review-static-final.json) cerró los hallazgos sobre esos cambios sin P1/P2 pendientes en el delta revisado.

## Seis casos de cierre

| Caso | Evidencia observada |
|---|---|
| Conversación nueva | Dos sesiones independientes reciben tres pistas exactas con ruta, símbolo y motivo. |
| Consulta irrelevante | El proveedor recibe la petición sin pistas. Una sesión con índice en cola también continúa sin ellas. |
| Compactación y reanudación | Épocas 2→3→4; se revalida la revisión vigente de memoria y no se reinyectan pistas en la época nueva. |
| Desactivación | Los siete controles de configuración/entorno suprimen las pistas y conservan la cola sin nuevos automatismos. `codebase` solo se reconoce; su desactivación conserva el cuerpo de memoria pertinente. |
| Exclusión posterior al índice | La ruta ya indexada deja de entregarse tras cambiar la política. |
| Base ocupada | El hook MCP previamente inicializado responde vacío en 1.017 ms y acepta un ping posterior. |

El máximo de índice inicial observado fue 280 tokens aproximados. Los bloques de consulta, contando recuerdos, pistas y envoltorio, midieron 1.103/1.200 y 1.840/2.000. Los contadores del hook conservaron 0 lecturas y 0 análisis de fuentes. Los procesos de las fixtures terminaron y los workers quedaron sin locks; los hooks del paquete desechable fueron restaurados.

## Trabajo delegado cerrado

- [x] Contexto y ranking: entrega transitoria, presupuesto compartido, evidencia de símbolos y pruebas del selector.
- [x] Configuración y motor: flag, admisión, pausa sin bloquear otros proyectos y regresión incremental.
- [x] Integración nativa: peticiones al proveedor, controles, seis cierres, auditoría y limpieza.
- [x] Integración principal: esquemas, documentación, compilación, regresiones, revisión y checklist del plan.

## Límites y resultados conservados

- Los positivos nativos esperan un índice listo mediante un hook de solo lectura añadido únicamente al paquete desechable. Esa espera no mide latencia del producto ni garantiza pistas en el primer prompt. Los escenarios de proveedor usan una base libre; la ocupación se comprueba por MCP ya inicializado.
- `native-context-2` omitió pistas en el primer positivo; se conserva su [diagnóstico](../../../codebase-intelligence-evidence/phase5-0.10.0/native-context-2/diagnosis.json). El reintento inicial no demostró la causa. La investigación posterior reprodujo la pérdida del encolado tras confirmar la captura y validó su [corrección atómica](codebase-intelligence-phase5-admission-fix-0.10.0.md).
- La etiqueta `high` usa evidencia léxica conservadora. El muestreo FTS de 128 candidatos puede omitir pistas válidas. Ambos casos de presupuesto nativo conservaron tres pistas; no se midió reducción de cantidad en esa vía. La prueba unitaria verifica el límite del envoltorio. No se abrió el corpus reservado de Fase 6 ni se midió calidad semántica o facturación.
- La fixture incremental de 64 usa una pausa artificial inicial de dos segundos para observar publicación y captura. No acredita escala ni latencia. La [evidencia anterior de 10k→100k](codebase-intelligence-phase4-0.10.0.md) se conserva; este cierre no repite ese ensayo ni el wrapper completo `build.ps1 -Test`. Tampoco instala el candidato en el perfil real.
- El arnés pequeño se adaptó a `context.enabled=true`, requerido ahora para automatismos. Se conservan los intentos fallidos previos de la fixture. Las comprobaciones de mantenimiento/purga rechazadas por clientes activos no se presentan como casos positivos.
- Permanece una fila TTL sintética del actor MCP ocupado, sin proceso asociado. La revisión automática rechazó borrar un SQLite sintético de 20 KiB en temporales con «blocked by policy»; [metadatos del residuo](../../../codebase-intelligence-evidence/phase5-0.10.0/cleanup-self-check.json). No afecta al repositorio ni a los perfiles reales.
