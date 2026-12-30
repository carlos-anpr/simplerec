<p align="center">
  <img src="docs/img/icono.png" width="96" alt="Icono de SimpleRec">
</p>

<h1 align="center">SimpleRec</h1>

<p align="center">
  <b>Graba tu pantalla y tu voz sin pelearte con el programa.</b><br>
  Eliges qué enseñar, pulsas <kbd>Ctrl</kbd>+<kbd>Alt</kbd>+<kbd>R</kbd> y a explicar.
</p>

<p align="center">
  <a href="../../releases/latest"><img alt="Descargar para Windows" src="https://img.shields.io/badge/Descargar-Windows%20x64-E0483C?style=for-the-badge"></a>
  <img alt="Instalador de 7,6 MB" src="https://img.shields.io/badge/Instalador-7%2C6%20MB-2B2826?style=for-the-badge">
  <img alt="Hecho en Rust con Slint" src="https://img.shields.io/badge/Rust-Slint-2B2826?style=for-the-badge&logo=rust&logoColor=white">
  <a href="LICENSE"><img alt="Licencia MIT" src="https://img.shields.io/badge/Licencia-MIT-2B2826?style=for-the-badge"></a>
</p>

![SimpleRec: elegir qué grabar, la barra flotante y el vídeo terminado](docs/img/portada.png)

SimpleRec es una grabadora de pantalla para Windows pensada para **tutoriales, demos y explicaciones**. No hay escenas, mezcladores ni paneles que aprender. Sin cuenta, sin nube y sin telemetría: tus vídeos no salen de tu equipo.

## Por qué te va a gustar

| | |
|---|---|
| ⚡ **Instantánea** | Sin cuenta atrás, empieza a grabar en 0,3 s. Al terminar guarda en 0,4 s: el MP4 ya está listo, sin conversiones. |
| 🪶 **Ligera** | La gráfica codifica el vídeo. Grabar a 1080p y 30 fps gasta en torno al 7 % de *un solo núcleo*. |
| 🛟 **No pierde tu trabajo** | Si se cierra de golpe a mitad, al volver a abrirla recupera la grabación. |
| 🫥 **Se quita de en medio** | La barra flotante no sale en el vídeo ni le quita el foco a lo que estás enseñando. |
| 🎙️ **Pensada para tu voz** | Medidores en vivo, reducción de ruido, y voz y sistema en pistas separadas para editar después. |

## Tres pasos

**1. Elige** pantalla, ventana o área. El recuadro se dibuja con precisión de píxel, y con <kbd>Mayús</kbd> queda en 16:9.

![Selector de área con medidas, tiradores y botones](docs/img/area.png)

**2. Graba.** Una barra discreta te dice que todo va bien: tiempo, nivel de tu voz, silencio, pausa y fin.

![La barra flotante en la cuenta atrás, grabando, en pausa y guardando](docs/img/barra.png)

**3. Listo.** Reproduce, renombra, copia el archivo para pegarlo donde quieras o mándalo a la papelera.

## Atajos

Funcionan desde cualquier aplicación y se cambian en *Ajustes → Atajos*.

| Atajo | Acción |
|---|---|
| <kbd>Ctrl</kbd>+<kbd>Alt</kbd>+<kbd>R</kbd> | Grabar, o cancelar la cuenta atrás |
| <kbd>Ctrl</kbd>+<kbd>Alt</kbd>+<kbd>P</kbd> | Pausar y reanudar |
| <kbd>Ctrl</kbd>+<kbd>Alt</kbd>+<kbd>S</kbd> | Finalizar |
| <kbd>Ctrl</kbd>+<kbd>Alt</kbd>+<kbd>M</kbd> | Silenciar el micrófono |
| <kbd>Ctrl</kbd>+<kbd>Alt</kbd>+<kbd>H</kbd> | Mostrar u ocultar la barra |

## Los ajustes que importan, explicados

![Ajustes de vídeo, audio y general, en tema claro y oscuro](docs/img/ajustes.png)

- **Vídeo:** de 720p a la resolución original, 30 o 60 fps, en H.264 (se abre en todas partes) o HEVC (ocupa menos).
- **Audio:** elige micrófono y salida, ajusta cada volumen y activa la reducción de ruido.
- **Aspecto:** tema claro, oscuro o el de Windows.

El [manual](docs/MANUAL.md) explica cada opción y cuál conviene para un tutorial.

## Instalar

Descarga **`SimpleRec-1.0.0-instalador.exe`** de la [última versión](../../releases/latest) y ábrelo. Se instala solo para tu usuario, sin pedir administrador. Si prefieres no instalar nada, usa el `.zip` portable.

> [!NOTE]
> El instalador no está firmado, así que Windows SmartScreen puede avisar la primera vez: *Más información → Ejecutar de todas formas*. `SHA256SUMS.txt` sirve para comprobar la descarga.

**Requisitos:** Windows 11, o Windows 10 versión 2004 o posterior, de 64 bits. HEVC necesita una gráfica que lo admita.

## Medido, no prometido

Medidas propias en Windows 11 con una NVIDIA GTX 1650 y una pantalla de 1080p a 60 Hz:

| | |
|---|---|
| Fotogramas perdidos en 50 s a 60 fps | **0 de 3.001** |
| Deriva entre sonido e imagen en esos 50 s | **3 ms** |
| Adelanto del sonido respecto a la imagen | 21-35 ms |
| CPU con la ventana abierta, sin micrófono | 0-2 % de un núcleo |

Aún no se ha probado con varios monitores, 4K, 144 Hz, escalas distintas del 100 %, gráficas AMD o Intel, ni en Windows 10. Si usas alguna de esas configuraciones, [cuéntame cómo te va](../../issues).

## Por dentro

```mermaid
flowchart LR
    P["Pantalla<br/>WGC · DXGI"] --> G["GPU<br/>NV12"]
    G --> V["H.264 / HEVC<br/>Media Foundation"]
    M["Micrófono"] --> R["Reducción de ruido"] --> X["Mezclador"]
    S["Audio del sistema<br/>WASAPI"] --> X
    X --> A["AAC"]
    V --> F[("MP4<br/>recuperable")]
    A --> F
```

- **`crates/engine`**: captura, audio, codificación y recuperación. No sabe nada de la interfaz.
- **`crates/app`**: ventana, barra, selector de área, atajos y bandeja, con [Slint](https://slint.dev).
- **`herramientas`**: pruebas que manejan la aplicación de verdad y examinan los vídeos que deja.

La captura, el audio y la codificación van en hilos propios para que la interfaz siga fluida. El reparto está en [docs/CONTRATO.md](docs/CONTRATO.md).

### Compilar

Hace falta [Rust](https://rustup.rs) con MSVC y, para el instalador, [Inno Setup 6](https://jrsoftware.org/isinfo.php).

```powershell
cargo run --release -p simplerec     # compilar y abrir
cargo test                           # pruebas (algunas abren ventanas)
.\instalador\construir.ps1           # instalador y portable en dist\
python herramientas\e2e.py target\release\simplerec.exe    # recorrido completo
```

## Créditos y licencia

El motor de grabación parte de [**Tinycorder**](https://github.com/25Dark25/Tinycorder), de Darkk, con licencia MIT: gracias por una base excelente. La interfaz está hecha con [Slint](https://slint.dev).

SimpleRec se publica con [licencia MIT](LICENSE). Las licencias de las bibliotecas incluidas están en [docs/LICENCIAS-TERCEROS.txt](docs/LICENCIAS-TERCEROS.txt).
