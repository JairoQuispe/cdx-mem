# Evidencia de Fase 0 de Codebase Intelligence

La Fase 0 quedó completada el 28 de diciembre de 2026 sobre el commit `fe1148bbde580325e35d1c29aafd06bc56f037a4246aa0857b9418cdeaf964bf`. Las cuatro tareas y el criterio de cierre del plan tienen evidencia verificada.

Los artefactos están fuera del repositorio en [phase0-0.10.0](C:/PROGRAMACION/codebase-intelligence-evidence/phase0-0.10.0). Así las etiquetas, respuestas esperadas y manifiestos no entran en el árbol que indexará el producto.

## Paquete y fuente de referencia

Se conserva el paquete completo de 0.9.0, con 13 archivos, en [package-0.9.0](C:/PROGRAMACION/codebase-intelligence-evidence/phase0-0.10.0/baseline/package-0.9.0). El inventario registra ruta, tamaño y SHA-256 de cada archivo. Ejecutable, relay, fuentes y launchers se contrastaron con los metadatos del runtime.

| Referencia | SHA-256 |
|---|---|
| Ejecutable 0.9.0 | `5dc9a0b3b03ef3742151b14fe098eee79081f69c22493aa6d6b3d57054e24ac2` |
| Archivo limpio del commit | `db81e5d89ca41b1487d7d0ab455fc75224091c4670fad178f898baeff7d88fd1` |
| Inventario del paquete | `8433a4e3e3a3a03ad7b3197d67ac8918ac33349abfcafea2d1f6ba6dd65e950f` |

[reference.json](C:/PROGRAMACION/codebase-intelligence-evidence/phase0-0.10.0/baseline/reference.json) registra máquina, herramientas y condiciones. El archivo de Git contiene 171 archivos, incluidos 26 Rust. La relación del ejecutable con el commit se apoya en el SHA del informe versionado de 0.9.0. No se repitió la compilación histórica.

El primer intento detectó CRLF frente a LF en fuentes del paquete y quedó conservado como `baseline-attempt1-eol`. La comparación final normaliza únicamente esos finales de línea al contrastar texto. Los inventarios del paquete conservan los hashes de los bytes exactos.

## Búsquedas literales

[codebase-phase0.py](../../scripts/benchmarks/codebase-phase0.py) ejecutó búsquedas por ruta e identificador en dos extracciones limpias del mismo commit. Conserva comandos, códigos de salida y resultados. Las dos ejecuciones dieron resultados exactamente iguales.

| Caso | Rutas encontradas | Líneas de coincidencias |
|---|---:|---:|
| Prioridad de pendientes, inicio y reanudación | 2 | 6 |
| Filtro de rutas sensibles y prueba de exclusión | 2 | 5 |
| Purga, borrado del grafo y prueba de aislamiento | 3 | 7 |

Los resultados completos están en [literal-searches-1.json](C:/PROGRAMACION/codebase-intelligence-evidence/phase0-0.10.0/baseline/literal-searches-1.json) y [literal-searches-2.json](C:/PROGRAMACION/codebase-intelligence-evidence/phase0-0.10.0/baseline/literal-searches-2.json). Su SHA común es `e43687409ea04ce9745f1a57a3a9a418c12fe613ea732b97640b52ede5fc9f34`.

## Evaluación reservada

Un subagente distinto preparó 20 tareas positivas y 5 negativas sobre el código Rust real de `src/` en el commit fijado. Las positivas se distribuyen en cuatro grupos de cinco, combinando español e inglés con identificadores exactos y lenguaje natural. Cada etiqueta incluye rutas imprescindibles, rutas prohibidas y motivos. Las positivas añaden citas y símbolos contrastados con Git. Las negativas esperan abstención y registran marcadores ausentes en las 25 fuentes Rust de `src/`.

| Archivo externo | SHA-256 |
|---|---|
| Consultas | `d990beb58e02d25831ca39b6cd983995f13f36a0adcdcacc8b398df1721d611c` |
| Etiquetas | `0bff655890e3a6cfe262f2fa9106f7e05f91d55a9b55f65e69927e47e7ef79cd` |
| Manifiesto | `d6ee9f6794b01a01fd0f3d786239902aaf8207618bd6bdb5e32ac749b5dca0d4` |

El [manifiesto](C:/PROGRAMACION/codebase-intelligence-evidence/phase0-0.10.0/evaluation/manifest.json) fija commit y hashes. No hay tareas históricas, por lo que no interviene información de commits posteriores. Se excluyeron los tres casos de desarrollo. Las consultas y las etiquetas permanecen fuera del árbol del producto y reservadas para la Fase 6.

El autor no llamó `ctx_index` sobre esos archivos ni imprimió consultas o etiquetas en las salidas de Context Mode. El código de autoría enviado a `ctx_execute` sí incluyó las consultas como argumento de entrada. No se auditó la retención interna de esos argumentos. La reserva acredita separación del árbol y del ajuste del buscador, sin garantizar aislamiento de todos los registros de herramientas.

Para evaluar en la Fase 6, usar un perfil de Codex y datos de Context Mode nuevos, sin el historial de autoría. El repositorio analizado debe ser el commit fijado y los archivos de consultas y etiquetas deben permanecer fuera de su raíz.

La independencia se basa en la separación de autoría, la reserva de los datos y la ausencia de implementación o ajustes del ranking durante esta fase. El [verificador](../../scripts/benchmarks/verify-codebase-evaluation.py) comprueba integridad y correspondencia con las fuentes. Estos controles no miden la calidad del futuro buscador.

## Repositorios para medir escala

[codebase.py](../../scripts/benchmarks/codebase.py) genera repositorios Git deterministas con archivos Rust, configuración y documentación. La misma semilla produce el mismo inventario en la autocomprobación. Otra semilla cambia el contenido. Una muestra de 96 archivos compiló con `rustc`.

| Árbol generado | Archivos Rust | Bytes de contenido | Llamadas explícitas esperadas |
|---|---:|---:|---:|
| 10.000 archivos | 8.012 | 16.159.840 | 25.426 |
| 100.000 archivos | 80.012 | 164.413.960 | 255.831 |

Los manifiestos viven junto a cada carpeta `repo/`, fuera del árbol indexable. Registran semilla, inventario, tamaños, hashes y estructura esperada. Las profundidades van de 0 a 7. Los tamaños distintos son 339 y 430, respectivamente. Hay símbolos homónimos y entre cero y seis llamadas por función principal.

El cotejo leyó los archivos generados, comparó sus hashes, comprobó funciones y llamadas esperadas y enumeró los árboles para detectar archivos faltantes o añadidos. Ambos tamaños terminaron con `verified=true` y código de salida cero. La semilla usada fue `2026100`.

El [resumen de escala](C:/PROGRAMACION/codebase-intelligence-evidence/phase0-0.10.0/scale/summary.json) tiene SHA-256 `3406fb80301a70e599015af86448fb965ccac6b8f4c26240332a267cefa96c5c`. Los inventarios tienen SHA `9886fb13ff17e99898507ae345a7ce743b2d3b280904fc14dc77659a53f78141` para 10.000 y `83871b700e01cee415204fa370dfc57c6c0b37abf0fafc3743d76d591d4126bc` para 100.000 archivos.

Ambos manifiestos registran `analyzed_files=0` y `analysis_status=not_run_phase0`. Los recuentos de llamadas son propiedades conocidas de las fuentes sintéticas. No son resultados del futuro analizador.

## Comprobaciones ejecutadas

[checks.json](C:/PROGRAMACION/codebase-intelligence-evidence/phase0-0.10.0/checks.json) conserva los comandos, resultados y hashes de los tres scripts.

- El congelado prueba copia idéntica, detección de alteraciones y rechazo de destinos dentro del repositorio.
- El verificador del corpus rechaza ocho mutaciones, ejecución con `python -O` y objetos Git de tipo `tree` en lugar de commits. Se comprobó también el rechazo de consultas alteradas por hash.
- El generador comprueba igualdad con la misma semilla, variación con otra, recuentos, hashes y destinos de llamadas. Rechaza destinos existentes y contenido alterado.

La revisión del hilo encontró los casos de cita vacía, ejecución optimizada y objeto Git incorrecto. Se corrigieron y volvieron a comprobar sin cambiar consultas ni etiquetas. El código del producto, sus dependencias y el ranking de 0.9.0 conservan el contenido del commit base. No fue necesario ejecutar la suite Rust para estos scripts de preparación.

## Delegación y revisión

Se repartieron el congelado, el corpus y el generador entre tres subagentes de Codex. El hilo `cdx-mem 0.10.0 — revisión de Fase 0`, ID `01a2bd1a-7cbd-7ec3-82c3-8efabc619a69`, pertenece al mismo proyecto y revisa las condiciones de cierre y los verificadores. El hilo principal supervisa su estado y recoge sus hallazgos.

La auditoría final de ese hilo confirmó el cierre de las cuatro tareas y del criterio de cierre, sin defectos materiales. Contrastó paquete, búsquedas, resúmenes, manifiestos y hashes sin abrir el corpus reservado ni repetir el recorrido completo de 100.000 archivos.

Context Mode se usó mediante su MCP para indexar y consultar las fuentes de los casos de desarrollo y revisar los scripts. [context-mode.json](C:/PROGRAMACION/codebase-intelligence-evidence/phase0-0.10.0/context-mode.json) conserva llamadas de indexación y búsqueda sin errores. La evidencia del hilo se guarda en [review-thread.json](C:/PROGRAMACION/codebase-intelligence-evidence/phase0-0.10.0/review-thread.json).

## Reproducción

Los destinos de generación y congelado deben ser nuevos. Los comandos siguientes reproducen la preparación en otra carpeta.

```powershell
py -3 -B scripts/benchmarks/codebase-phase0.py --self-check
py -3 -B scripts/benchmarks/verify-codebase-evaluation.py --self-check
py -3 -B scripts/benchmarks/codebase.py --self-check
py -3 -B scripts/benchmarks/codebase-phase0.py --output C:/PROGRAMACION/codebase-intelligence-evidence/phase0-repeat/baseline
py -3 -B scripts/benchmarks/codebase.py --sizes 10000 100000 --artifacts C:/PROGRAMACION/codebase-intelligence-evidence/phase0-repeat/scale
py -3 -B scripts/benchmarks/verify-codebase-evaluation.py --evaluation-root C:/PROGRAMACION/codebase-intelligence-evidence/phase0-0.10.0/evaluation
```

Las pruebas usan carpetas temporales y artefactos externos. No se accede a bases reales ni se cambia el perfil global, la instalación o el esquema. Las métricas de recuperación, latencia y consumo del indexador se verificarán después de implementarlo.
