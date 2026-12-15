# `foam-unsch-watch` — Monitor Hidráulico en Rust para Canales Abiertos en OpenFOAM

Herramienta TUI/CLI ultraligera (~2 MB en binario único) diseñada específicamente para monitorear simulaciones CFD de **sistemas de canales abiertos a superficie libre** en OpenFOAM (**ESI/OpenCFD** y **Foundation**).

---

## 1. ¿Dónde SÍ usar y dónde NO usar `foam-unsch-watch`?

### Dónde SÍ usar
- **Canales rectos, prismáticos y transiciones** a superficie libre (`interFoam`, `interIsoFoam`, `foamRun -solver incompressibleVoF`).
- **Canales curvos:** control de balance de masa y detección temprana de **desbordamiento por peralte** en el parche superior `atmosphere`, más seguimiento de tirantes/presiones (`probes`).
- **Rápidas y pozas disipadoras:** media móvil configurable para suavizar las pulsaciones naturales del resalto hidráulico, vigilancia de `alphaCo_max` (Courant de interfaz) y detección de colapso de `deltaT`.
- **Canales de derivación / partidores:** balance multi-salida ($\sum Q_{\text{in}} = \sum Q_{\text{out}}$) y porcentaje de reparto de caudal por cada ramal en tiempo real.

### Dónde NO usar
- Tuberías cerradas a presión sin superficie libre (salvo configurando flujo monofásico sin `atmosphere` ni `alpha.*`).
- Llenado o vaciado puro de embalses/estanques sin descarga continua.
- Rotura de presa puramente transitoria (`damBreak`) donde nunca se busca régimen permanente $Q_{\text{entra}} = Q_{\text{sale}}$.
- Solvers compresibles donde el campo `phi` represente flujo másico ($\text{kg/s}$) y no volumétrico ($\text{m}^3/\text{s}$).

---

## 2. Compatibilidad dual: OpenFOAM ESI/OpenCFD vs OpenFOAM Foundation

`foam-unsch-watch init` detecta automáticamente la rama mediante `$WM_PROJECT_VERSION` y la estructura de `system/controlDict` / `constant/`, o permite forzarla con `--flavor esi|of11|of12`:

| Característica | OpenFOAM ESI (`v2012`–`v2412+`) | OpenFOAM Foundation (`OF10`–`OF11`) | OpenFOAM Foundation (`OF12+`) |
| :--- | :--- | :--- | :--- |
| Solver VOF típico | `interFoam` | `interFoam` / `foamRun` | `foamRun -solver incompressibleVoF` |
| `libs` en `functionObjects` | `("libfieldFunctionObjects.so")` | `(fieldFunctionObjects)` | `(fieldFunctionObjects)` |
| Selector de volumen (`volFieldValue`) | `regionType all;` | `regionType all;` | `select all;` |
| Peso VOF de agua (`surfaceFieldValue`) | `weightField alpha.water;` | `weightField alpha.water;` | `weightField alpha.water;` |

---

## 3. Cómo instalar, compilar y publicar

### Instalar desde crates.io (cuando esté publicado)
```bash
cargo install foam-unsch-watch
```

### En Linux / WSL2 / macOS desde fuente
```bash
cd foam-unsch-watch
cargo test
cargo build --release
# El binario queda en target/release/foam-unsch-watch
```

### Binario estático único para cualquier servidor Linux (con Docker)
```bash
cd foam-unsch-watch
docker build --output type=local,dest=./dist .
# Instala ./dist/foam-unsch-watch en /usr/local/bin/foam-unsch-watch
```

### Publicación automática en GitHub Releases + crates.io
Al crear y subir un tag de versión (por ejemplo `v0.1.0`) en GitHub con el secreto `CARGO_REGISTRY_TOKEN` configurado, el workflow [.github/workflows/release.yml](.github/workflows/release.yml) ejecuta `cargo test`, genera el binario estático `x86_64-unknown-linux-musl` y publica el crate automáticamente.

---

## 4. Flujo de trabajo rápido

1. **Ver guía hidráulica de aplicación:**
   ```bash
   foam-unsch-watch info
   ```
2. **Probar el tablero TUI y las alertas sin esperar a un caso real:**
   ```bash
   foam-unsch-watch demo --profile rapida-poza
   foam-unsch-watch demo --profile derivacion
   foam-unsch-watch demo --profile curvo --fault overflow
   ```
3. **Configurar un caso OpenFOAM existente (crea copia `controlDict.foam-unsch-watch.bak`):**
   ```bash
   foam-unsch-watch init -C /ruta/al/caso
   ```
4. **Ejecutar tu solver guardando el log (opcional pero recomendado para `alphaCo`, `Co_max` y `ETA` fino):**
   ```bash
   interFoam | tee log.interFoam
   # o en paralelo:
   mpirun -np 8 foamRun -solver incompressibleVoF -parallel | tee log.foamRun
   ```
5. **Monitorear en vivo o consultar estado en scripts:**
   ```bash
   foam-unsch-watch -C /ruta/al/caso
   foam-unsch-watch status -C /ruta/al/caso --json
   ```

---

## 5. Controles interactivos en la terminal

- **`[G]` Checkpoint:** envía `SIGUSR1` al solver local (si `writeNowSignal 10;` está activo en OpenFOAM, guarda sin detener).
- **`[P]` Pausar / Ajustar:** escala `maxCo` / `maxAlphaCo` (si `adjustTimeStep yes`) o `deltaT` en caliente mediante escritura atómica, o pausa/reanuda el proceso (`SIGSTOP`/`SIGCONT`).
- **`[X]` Guardar y Abortar:** escribe `stopAt writeNow;` de forma atómica en `system/controlDict`.
- **`[E]` Exportar Reporte:** genera `foam-unsch-watch-report.txt` en la carpeta del caso.
- **`[?]` Guía de Uso:** muestra el ámbito de aplicación hidráulico dentro de la terminal.
