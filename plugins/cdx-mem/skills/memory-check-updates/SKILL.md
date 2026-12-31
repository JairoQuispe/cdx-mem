---
name: memory-check-updates
description: Comprueba si hay una versión estable más reciente del plugin cdx-mem para Windows en GitHub. Úsala para consultar la versión instalada o saber si hay actualizaciones disponibles.
---

# Comprobar actualizaciones de cdx-mem

Resuelve [el gestor incluido](../../scripts/manage-memory.ps1) respecto a esta skill instalada. Usa su ruta absoluta en PowerShell 7.3 o posterior desde el proyecto del usuario.

```powershell
pwsh -NoProfile -File $gestor -Action CheckUpdate -Json
```

Conserva el perfil de Codex del usuario. Si indicó un perfil o ejecutable personalizado, pasa `-CodexHome` o `-CodexExe`. No uses un gestor del proyecto de trabajo en lugar del que acompaña a esta skill.

Si `ok` es verdadero, informa de `installedVersion`, `latestVersion` y `updateAvailable`. Si hay una versión superior, menciona `$cdx-mem:memory-update-plugin`. Si falla, comunica el motivo y deja la disponibilidad sin confirmar. Termina tras la consulta, sin descargar el ZIP ni iniciar la actualización.
