"""Maneja la aplicación de verdad, con atajos globales F13-F17, y comprueba los vídeos que deja.

    python herramientas/e2e.py RUTA\\simplerec.exe [escenario ...]     (sin escenarios: todos)

Usa ajustes propios en pruebas/e2e, no los del usuario. Cierra solo los procesos que abre.
"""
import ctypes, json, shutil, subprocess, sys, time
from ctypes import wintypes
from pathlib import Path

RAIZ = Path(__file__).resolve().parent.parent
BASE = RAIZ / "pruebas" / "e2e"
GRABAR, PAUSAR, FINALIZAR, BARRA, SILENCIAR = range(0x7C, 0x81)  # F13-F17
u32, k32 = ctypes.WinDLL("user32", use_last_error=True), ctypes.WinDLL("kernel32", use_last_error=True)
u32.SetProcessDpiAwarenessContext(ctypes.c_void_p(-4))
fallos = []


def comprobar(nombre, bien, detalle=""):
    print(f"  {'OK   ' if bien else 'FALLO'} {nombre}{f' ({detalle})' if detalle != '' else ''}", flush=True)
    if not bien:
        fallos.append(nombre)


def pulsar(vk):
    u32.keybd_event(vk, 0, 0, 0)
    time.sleep(0.03)
    u32.keybd_event(vk, 0, 2, 0)


def esperar(condicion, plazo=10.0, cada=0.05):
    fin = time.time() + plazo
    while time.time() < fin:
        if v := condicion():
            return v
        time.sleep(cada)
    return None


class App:
    def __init__(self, exe, nombre, limpiar=True, **ajustes):
        self.dir = BASE / nombre
        if limpiar:
            shutil.rmtree(self.dir, ignore_errors=True)
        self.videos, self.datos = self.dir / "videos", self.dir / "datos"
        self.datos.mkdir(parents=True, exist_ok=True)
        if limpiar:
            base = dict(carpeta=str(self.videos), cuenta_atras=0, mic=False, sistema=True, fps=30, atajos=dict(
                grabar="F13", pausar="F14", finalizar="F15", barra="F16", silenciar="F17"))
            (self.datos / "ajustes.json").write_text(json.dumps(base | ajustes), encoding="utf-8")
        t = time.time()
        self.p = subprocess.Popen([str(exe), "--datos", str(self.datos)], stderr=subprocess.PIPE, text=True)
        self.abierta = esperar(lambda: self.ventana("SimpleRec"), 15)
        self.arranque = time.time() - t
        time.sleep(1.2)  # fuentes, miniaturas y atajos

    def ventana(self, titulo, oculta=False):
        """La ventana de este proceso con ese título; solo si se ve, salvo `oculta`."""
        halladas = []

        @ctypes.WINFUNCTYPE(wintypes.BOOL, wintypes.HWND, wintypes.LPARAM)
        def ver(h, _):
            pid = wintypes.DWORD()
            u32.GetWindowThreadProcessId(h, ctypes.byref(pid))
            texto = ctypes.create_unicode_buffer(200)
            u32.GetWindowTextW(h, texto, 200)
            if pid.value == self.p.pid and texto.value == titulo and (oculta or u32.IsWindowVisible(h)):
                halladas.append(h)
            return True

        u32.EnumWindows(ver, 0)
        return halladas[0] if halladas else None

    def grabadas(self):
        return sorted(self.videos.glob("*.mp4")) if self.videos.exists() else []

    def cpu(self, segundos=2.0):
        """Porcentaje de un núcleo."""
        def total():
            t = [wintypes.FILETIME() for _ in range(4)]
            k32.GetProcessTimes(wintypes.HANDLE(int(self.p._handle)), *map(ctypes.byref, t))
            return sum((x.dwHighDateTime << 32 | x.dwLowDateTime) / 1e7 for x in t[2:])
        a, t = total(), time.time()
        time.sleep(segundos)
        return (total() - a) / (time.time() - t) * 100

    def empezar(self):
        pulsar(GRABAR)
        t = time.time()
        esperar(lambda: any(f.stat().st_size > 0 for f in self.grabadas()), 10, 0.02)
        return time.time() - t

    def terminar(self):
        """Finaliza la grabación y espera a que la ventana vuelva."""
        pulsar(FINALIZAR)
        t = time.time()
        vuelta = esperar(lambda: self.ventana("SimpleRec"), 15)
        return time.time() - t if vuelta else None

    def cerrar(self):
        if h := self.ventana("SimpleRec"):
            u32.PostMessageW(h, 0x0010, 0, 0)
        try:
            codigo = self.p.wait(10)
        except subprocess.TimeoutExpired:
            self.p.kill()
            codigo = "colgado"
        comprobar("se cierra sola y sin error", codigo == 0, codigo)


def en_capturas(h):
    """Si la ventana sale en las capturas de pantalla."""
    v = wintypes.DWORD()
    u32.GetWindowDisplayAffinity(h, ctypes.byref(v))
    return v.value == 0


def verificar(video, *opciones):
    r = subprocess.run([sys.executable, str(RAIZ / "herramientas" / "verificar.py"), str(video), "--silencio", *map(str, opciones)],
                       capture_output=True, text=True, encoding="utf-8", errors="replace")
    comprobar(f"vídeo correcto {' '.join(map(str, opciones))}", r.returncode == 0)
    if r.returncode:
        print("\n".join("        " + l for l in (r.stdout + r.stderr).splitlines()))


def normal(exe):
    a = App(exe, "normal")
    comprobar("la ventana aparece", a.abierta, f"{a.arranque:.2f} s")
    comprobar("la ventana sale en las capturas", en_capturas(a.abierta))
    comprobar("CPU en reposo con la ventana abierta", (c := a.cpu()) < 6, f"{c:.1f} %")
    inicio = a.empezar()
    comprobar("empieza rápido", inicio < 1.5, f"{inicio:.2f} s")
    comprobar("la ventana se esconde", esperar(lambda: not a.ventana("SimpleRec"), 2))
    barra = esperar(lambda: a.ventana("SimpleRec barra"), 2)
    comprobar("sale la barra", barra)
    comprobar("la barra no sale en las capturas ni quita el foco", not en_capturas(barra) and u32.GetForegroundWindow() != barra)
    t = time.time()
    comprobar("CPU grabando", (c := a.cpu(3)) < 40, f"{c:.1f} %")
    pulsar(BARRA)
    comprobar("la barra se oculta", esperar(lambda: not a.ventana("SimpleRec barra"), 2))
    pulsar(BARRA)
    comprobar("la barra vuelve", esperar(lambda: a.ventana("SimpleRec barra"), 2))
    time.sleep(0.2)
    comprobar("y sigue sin quitar el foco", not en_capturas(barra) and u32.GetForegroundWindow() != barra
              and u32.GetWindowLongW(barra, -20) & 0x08000080 == 0x08000080)
    time.sleep(max(0, 6 - (time.time() - t)))
    dura = time.time() - t
    fin = a.terminar()
    comprobar("guarda y vuelve", fin is not None and fin < 2, fin and f"{fin:.2f} s")
    comprobar("hay un solo vídeo", len(a.grabadas()) == 1, len(a.grabadas()))
    for v in a.grabadas():
        verificar(v, "--codec", "h264", "--fps", 30, "--duracion", f"{dura:.2f}", "--tolerancia", 0.6, "--audio", 1)
    comprobar("al volver, la ventana sale en las capturas", esperar(lambda: en_capturas(a.ventana("SimpleRec")), 3))
    a.cerrar()


def pausa(exe):
    a = App(exe, "pausa", fps=60)
    a.empezar(); time.sleep(3)
    pulsar(PAUSAR); time.sleep(3)
    pulsar(PAUSAR); time.sleep(3)
    a.terminar()
    for v in a.grabadas():
        verificar(v, "--fps", 60, "--duracion", 6, "--tolerancia", 0.6, "--audio", 1)
    a.cerrar()


def cuenta_atras(exe):
    a = App(exe, "cuenta", cuenta_atras=3)
    pulsar(GRABAR); time.sleep(1.2)
    comprobar("durante la cuenta hay barra y no hay vídeo", a.ventana("SimpleRec barra") and not a.grabadas())
    pulsar(GRABAR)
    comprobar("se cancela y vuelve la ventana", esperar(lambda: a.ventana("SimpleRec"), 3))
    time.sleep(2.5)
    comprobar("cancelada, no graba nada", not a.grabadas())
    pulsar(GRABAR)
    comprobar("al acabar la cuenta, graba", esperar(a.grabadas, 5))
    time.sleep(2)
    a.terminar()
    a.cerrar()


def rapido(exe):
    """Empezar y parar sin respiro, y pulsaciones a destiempo."""
    a = App(exe, "rapido")
    for i in range(6):
        a.empezar(); time.sleep(0.3 + 0.15 * i)
        if a.terminar() is None:
            comprobar(f"vuelta {i}", False)
        time.sleep(0.2)
    comprobar("un vídeo por vuelta", len(a.grabadas()) == 6, len(a.grabadas()))
    for vk in (PAUSAR, FINALIZAR, BARRA, SILENCIAR, GRABAR, GRABAR, FINALIZAR, PAUSAR, GRABAR, FINALIZAR, FINALIZAR):
        pulsar(vk); time.sleep(0.06)
    time.sleep(2)
    if not a.ventana("SimpleRec"):
        a.terminar()
    comprobar("sigue viva", a.p.poll() is None and a.ventana("SimpleRec"))
    malos = [v.name for v in a.grabadas() if subprocess.run(["ffmpeg", "-v", "error", "-i", str(v), "-f", "null", "-"], capture_output=True).stderr]
    comprobar("todos se pueden leer", not malos, malos or len(a.grabadas()))
    a.cerrar()


def corte(exe):
    """Se mata a mitad: al abrir otra vez, la grabación se recupera."""
    a = App(exe, "corte")
    a.empezar(); time.sleep(4)
    a.p.kill(); a.p.wait()
    b = App(exe, "corte", limpiar=False)
    time.sleep(1)
    comprobar("queda el vídeo", len(b.grabadas()) == 1)
    for v in b.grabadas():
        verificar(v, "--fps", 30, "--duracion", 4, "--tolerancia", 1.5)
    comprobar("no queda nada pendiente", not list(b.datos.glob("*.pending")))
    b.cerrar()


def segunda(exe):
    a = App(exe, "segunda")
    u32.ShowWindow(a.ventana("SimpleRec"), 6)
    time.sleep(0.5)
    otra = subprocess.run([str(exe), "--datos", str(a.datos)], timeout=10)
    comprobar("la segunda copia se cierra", otra.returncode == 0)
    comprobar("y la primera se restaura", esperar(lambda: (h := a.ventana("SimpleRec")) and not u32.IsIconic(h), 3))
    a.cerrar()


def salir_grabando(exe):
    """Cerrar Windows o salir desde la bandeja no pierde la grabación."""
    a = App(exe, "salir", codec=1, calidad=2)
    a.empezar(); time.sleep(3)
    h = a.ventana("SimpleRec barra")
    u32.PostMessageW(h, 0x0010, 0, 0)
    time.sleep(0.5)
    comprobar("cerrar la barra no corta la grabación", a.p.poll() is None and a.ventana("SimpleRec barra"))
    a.terminar()
    for v in a.grabadas():
        verificar(v, "--codec", "hevc", "--fps", 30, "--duracion", 3.5, "--tolerancia", 1)
    a.cerrar()


def salir_contando(exe):
    """Salir durante la cuenta atrás cierra la aplicación sin grabar."""
    a = App(exe, "contando", cuenta_atras=5)
    pulsar(GRABAR); time.sleep(1.2)
    u32.PostMessageW(a.ventana("SimpleRec", oculta=True), 0x0010, 0, 0)
    try:
        codigo = a.p.wait(4)
    except subprocess.TimeoutExpired:
        a.p.kill()
        codigo = "sigue abierta"
    comprobar("se cierra sin grabar", codigo == 0 and not a.grabadas(), codigo)


def carpeta_mala(exe):
    """Con una carpeta imposible, avisa y vuelve, con cuenta atrás y sin ella."""
    for cuenta in (0, 3):
        a = App(exe, f"mala{cuenta}", cuenta_atras=cuenta, carpeta=str(BASE / f"mala{cuenta}" / "datos" / "ajustes.json" / "x"))
        pulsar(GRABAR)
        time.sleep(1.5)
        comprobar(f"vuelve sin quedarse a medias (cuenta {cuenta})", a.ventana("SimpleRec") and not a.ventana("SimpleRec barra"))
        a.cerrar()


def raton(h, *pasos):
    """Mensajes de ratón directos a la ventana: el puntero del usuario no se mueve."""
    for mensaje, x, y in pasos:
        u32.PostMessageW(h, mensaje, int(mensaje == 0x201), y << 16 | x)
        time.sleep(0.04)


def clic(h, x, y):
    raton(h, (0x200, x, y), (0x201, x, y), (0x202, x, y))
    time.sleep(0.8)


def teclear(h, *teclas):
    for vk in teclas:
        s = u32.MapVirtualKeyW(vk, 0) << 16
        u32.PostMessageW(h, 0x100, vk, 1 | s)
        time.sleep(0.03)
        u32.PostMessageW(h, 0x101, vk, 0xC0000001 | s)
        time.sleep(0.03)


def area(exe):
    """Dibujar un área con el ratón y el teclado, grabarla, renombrar el vídeo y descartarlo."""
    a = App(exe, "area", resolucion=0)
    h, selector = a.abierta, lambda: a.ventana("SimpleRec area")
    try:
        clic(h, 320, 66)
        comprobar("sin área elegida, se abre el selector", esperar(selector, 3))
        teclear(selector(), 0x1B)
        comprobar("Esc lo cierra", esperar(lambda: not selector() and a.ventana("SimpleRec"), 3))
        time.sleep(0.5)
        clic(h, 220, 243)  # Elegir área
        s = esperar(selector, 3)
        time.sleep(0.5)
        raton(s, (0x200, 300, 250), (0x201, 300, 250), *((0x200, 300 + 80 * k, 250 + 45 * k) for k in range(1, 9)), (0x202, 940, 610))
        time.sleep(0.3)
        teclear(s, 0x0D)
        comprobar("Intro lo acepta", esperar(lambda: not selector() and a.ventana("SimpleRec"), 3))
        time.sleep(0.8)
        a.empezar(); time.sleep(2)
        a.terminar()
        for v in a.grabadas():
            verificar(v, "--tamano", "640x360", "--fps", 30)
        time.sleep(0.5)
        clic(h, 300, 310)
        teclear(h, *b"AB", 0x0D)
        comprobar("cambia el nombre", esperar(lambda: any("ab" in v.stem.lower() for v in a.grabadas()), 3), [v.name for v in a.grabadas()])
        clic(h, 90, 625)
        comprobar("descartar pide confirmación", len(a.grabadas()) == 1)
        clic(h, 374, 621)
        comprobar("y lo manda a la papelera", esperar(lambda: not a.grabadas(), 5))
        a.cerrar()
    finally:
        if a.p.poll() is None:  # el selector tapa la pantalla: que nunca se quede abierto
            a.p.kill()


ESCENARIOS = {f.__name__: f for f in (normal, pausa, cuenta_atras, rapido, corte, segunda, salir_grabando,
                                      salir_contando, carpeta_mala, area)}

if __name__ == "__main__":
    exe = Path(sys.argv[1]).resolve()
    for nombre in sys.argv[2:] or ESCENARIOS:
        print(f"== {nombre}", flush=True)
        ESCENARIOS[nombre](exe)
    print(f"\n{'TODO BIEN' if not fallos else f'{len(fallos)} FALLOS: ' + '; '.join(fallos)}")
    sys.exit(bool(fallos))
