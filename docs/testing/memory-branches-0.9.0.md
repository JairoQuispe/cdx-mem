# Validación de Memory Branches 0.9.0

El paquete declara memoria schema 5, contexto 2 y worker 2. Las pruebas usan proyectos y perfiles desechables. El perfil habitual del usuario conserva su instalación anterior.

El ejecutable final tiene SHA-256 `5dc9a0b3b03ef3742151b14fe098eee79081f69c22493aa6d6b3d57054e24ac2`.

| Comprobación | Resultado y alcance |
|---|---|
| Compilación y paquete | `build.ps1` completado, launcher y payload vinculados al mismo hash. |
| Formato y Clippy | Comprobaciones aprobadas, con advertencias de Clippy tratadas como errores. |
| Motor Rust | 193 pruebas aprobadas con dos hilos. Incluyen migración desde schema 4, rollback, promoción con presupuesto insuficiente, purga aislada y cambios de rama del observador. |
| Memory Branches | Aprobada en el ejecutable final mediante CLI, MCP vivo y hooks. Cubre ramas, ámbito compartido, cursores, promoción, archivado, recreación, olvido, HEAD separado y worktrees. |
| Protocolo y grafo | Suites aprobadas en el ejecutable final. |

El [resumen local](../../target/memory-branches-validation.json) conserva los resultados y las referencias a los informes de integración.

Las suites nativas siguientes pasaron sobre el candidato `e877a53af5770d0bb470f772bbacd598af50e5f5ea1df72dd78ddeed653f20e5`. El ejecutable final añade al enum del observador el motivo `branch_changed`, con su regresión de lectura de trabajos en Rust.

| Suite nativa | Resultado |
|---|---|
| [Contexto](../../target/memory-branches-final-context/result.json) | Doce sesiones aprobadas, con compactación, reapertura, corrección, olvido, checkpoint y opt-outs. |
| [Paquete](../../target/memory-branches-final-package/result.json) | Instalación aislada y cuatro conversaciones nuevas aprobadas. |
| [Acceso progresivo](../../target/memory-branches-final-progressive/result.json) | Nueve herramientas públicas, índices y detalles, conflictos, concurrencia y aislamiento aprobados. |
| [Captura](../../target/memory-branches-final-capture/result.json) | Captura durable, subagentes y opt-outs aprobados. |
| [Observador](../../target/memory-branches-final-observer/result.json) | Ocho grupos aprobados, incluidos aislamiento, cuotas simuladas, cancelación y caída real del worker de prueba. |
| [Recuperación](../../target/memory-branches-final-retrieval/result.json) | Corpus congelado aprobado, recall macro 96,15 %, precisión de inyección 100 % y cero resultados prohibidos. Las paráfrasis independientes permanecen en 0/10. |

Los proveedores de estas suites son simulados y locales. No acreditan calidad semántica de un modelo ni facturación. Los dos launchers también pasaron sus pruebas de 900.000 bytes, argumentos, códigos de salida y retirada de caché.

La prueba adicional con el ejecutable 0.8 se detuvo ante `Close unverified legacy memory clients before migration or purge.`. Se conserva esa protección. La migración positiva y su rollback están comprobados en Rust, pero la actualización nativa completa desde 0.8 necesita una ventana sin esos clientes.

No se repitieron las pruebas manuales de GUI ni las mediciones de latencia. La promoción sigue siendo explícita y los recuerdos anteriores a 0.9 permanecen compartidos. El [contrato de ramas](../reference/branches-contract.md) documenta las decisiones y límites de la versión.
