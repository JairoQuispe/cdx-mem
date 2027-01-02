# cdx-mem 0.11.5

Esta publicación incorpora el hotfix de disponibilidad de memory_code y conserva el esquema de memoria 6.

Las revisiones automáticas que confirman que el árbol sigue igual conservan la publicación y su generación. Se verifican las rutas, la versión de caché, los metadatos y las huellas de archivos modificados o sin seguimiento. Las diferencias reales siguen el proceso incremental con publicación protegida.

Contexto e impacto repiten la lectura una vez después de un segundo cuando encuentran una reconciliación pendiente y un worker registrado y habilitado. Status conserva la respuesta inmediata. Una reconstrucción que dure más tiempo puede devolver queued o updating.

El fix incluye una prueba de regresión que comprueba contexto, impacto, archivos omitidos y una edición con el mismo tamaño y fecha. La validación previa del hotfix incluyó recuperación tras interrumpir el worker, equivalencia con una indexación nueva y 90 consultas sobre un repositorio de 288 archivos.

El ZIP contiene las fuentes del commit publicado, el gestor y el runtime verificado. Para instalarlo en otro host Windows x64, descarga también el archivo .sha256, comprueba la huella, extrae el paquete completo en una carpeta permanente y sigue INSTALAR.md con Codex cerrado.

El ejecutable de Windows carece de firma Authenticode. La publicación no modifica por sí sola una instalación existente.

La compilación 0.11.5 pasó formato, Clippy con advertencias tratadas como errores, 348 pruebas Rust y la aceptación básica de CLI/MCP y hooks. Se omitieron seis pruebas manuales. La prueba incremental de publicación usa 256 archivos y verifica recuperación, referencias, cambios externos y equivalencia con un índice nuevo. Este tamaño no acredita una prueba de escala a 10.000 o 100.000 archivos.
