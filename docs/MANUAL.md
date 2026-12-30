# Manual de SimpleRec

Grabadora de pantalla para tutoriales en Windows. Graba una pantalla, una ventana o un área dibujada, con micrófono y audio del sistema, y lo guarda en un MP4.

No es un editor de vídeo (no corta ni mezcla), no graba cámara web, no transmite ni usa escenas.

## Instalar
- Instalador (`dist\SimpleRec-<versión>-instalador.exe`): instala por usuario, sin administrador, en `%LOCALAPPDATA%\Programs\SimpleRec`; crea acceso en el menú Inicio y, opcionalmente, en el escritorio. Si SimpleRec está abierto, pide cerrarlo. Para desinstalar, usa «Desinstalar SimpleRec» del menú Inicio; no borra tus vídeos ni tus ajustes.
- Portable (`dist\SimpleRec-<versión>-portable.zip`): descomprime `simplerec.exe` y `LICENCIAS.txt` en cualquier carpeta y ejecuta `simplerec.exe`.

## Primer uso
1. Elige qué grabar: **Pantalla**, **Ventana** o **Área**. Con Área, dibuja el recuadro (Mayús lo fija a 16:9) y pulsa Intro; Esc cancela.
2. Comprueba el micrófono y el audio del sistema: cada fila muestra el dispositivo, su medidor y un interruptor.
3. Pulsa **Grabar** o `Ctrl+Alt+R`. La ventana se oculta, empieza la cuenta atrás (3 s por defecto) y aparece la barra flotante para pausar, silenciar o terminar.
4. Al terminar, la vista final permite reproducir, renombrar, mostrar en la carpeta, copiar el archivo, descartarlo (va a la papelera) o hacer otra grabación.

## Atajos por defecto
| Acción | Atajo |
|---|---|
| Grabar (y cancelar cuenta atrás) | Ctrl+Alt+R |
| Pausar o reanudar | Ctrl+Alt+P |
| Finalizar | Ctrl+Alt+S |
| Mostrar u ocultar la barra | Ctrl+Alt+H |
| Silenciar el micrófono | Ctrl+Alt+M |

Se cambian en **Ajustes > Atajos**: pulsa la fila, presiona la combinación y Esc para cancelar. Si otra aplicación usa el atajo o está repetido, se avisa en la fila; «Restaurar predeterminados» vuelve a estos.

## Ajustes
- **Vídeo**: Resolución (Original, 1440p, 1080p, 720p; nunca amplía), fps (30/60), Calidad (Media/Alta/Máxima), Códec (H.264/HEVC), Aceleración por hardware, Mostrar cursor y Cuenta atrás (sin pausa, 3 s, 5 s). Para tutoriales, lo razonable es 1080p, 30 fps, calidad Alta y H.264 (se abre en cualquier equipo); 60 fps si hay animaciones rápidas y Máxima si el texto pequeño debe verse nítido. HEVC solo está disponible si la gráfica lo admite y ahorra espacio. Sin aceleración por hardware se usa el codificador H.264 por software de Windows.
- **Audio**: Grabar micrófono, dispositivo de entrada, volumen del micrófono (0–200 %), Reducir ruido de fondo, Grabar audio del sistema, salida a capturar, volumen del sistema y Pistas de audio separadas (voz y sistema en pistas independientes, para editarlas después). Para narrar un tutorial: micrófono activado, reducir ruido si hay ventiladores o teclado, y volumen del sistema más bajo si tapara la voz.
- **General**: Carpeta de grabaciones, Tema (Sistema/Claro/Oscuro) y Mostrar barra flotante al grabar.

## Corte de luz
Mientras graba se anota la grabación pendiente en la carpeta de ajustes. Si el equipo se apaga de golpe o SimpleRec se cierra a la fuerza, al volver a abrirlo se repara el MP4 y se avisa («Se ha recuperado …»); si no se puede, se muestra el error.

## Dónde se guarda
- Vídeos: por defecto `%USERPROFILE%\Videos\SimpleRec`, con nombre `Grabación AAAA-MM-DD HH.MM.SS.mp4` (se puede cambiar en Ajustes > General).
- Ajustes y estado: `%APPDATA%\SimpleRec` (`ajustes.json` y marcadores de recuperación). El parámetro `--datos CARPETA` usa otra carpeta.

## Requisitos y límites
- Windows 10 versión 2004 (build 19041) o posterior, o Windows 11, de 64 bits.
- Los vídeos son MP4 (H.264 o HEVC). HEVC exige gráfica con codificación HEVC por hardware; si no, solo H.264.
- Solo Windows.

## Compilar, probar e instalar
Requisitos: Rust 1.95 o posterior; Inno Setup 6 para generar el instalador.
```powershell
cargo build --release -p simplerec
cargo test
cargo clippy --all-targets -- -D warnings
powershell -ExecutionPolicy Bypass -File instalador\construir.ps1
```
`construir.ps1` compila en release (`target\release\simplerec.exe`) y deja en `dist\` el ejecutable, `LICENCIAS.txt`, el zip portable, el instalador y sus SHA-256. `herramientas\verificar.py` analiza un MP4 (necesita ffmpeg y ffprobe en el PATH) y `herramientas\e2e.py` prueba la app con atajos F13–F17 usando ajustes propios.

## Créditos
- Motor basado en Tinycorder, licencia MIT (texto en `docs\LICENSE-Tinycorder.txt` y `LICENCIAS.txt`).
- Interfaz hecha con Slint (https://slint.dev), con su licencia gratuita para aplicaciones de escritorio.
