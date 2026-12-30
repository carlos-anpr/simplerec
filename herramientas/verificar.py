#!/usr/bin/env python3
"""Verificador de grabaciones de SimpleRec.

Comprueba contenedor, decodificacion, video, fotogramas, duraciones, estructura,
audio y (opcionalmente) sincronia entre destellos y pitidos. Muestra una linea
OK/FALLO por punto y sale con codigo 1 si algo falla.

Solo usa la biblioteca estandar de Python y ffmpeg/ffprobe del PATH.
"""

import argparse
import array
import json
import math
import os
import re
import subprocess
import sys
import tempfile
import time
from pathlib import Path

FFMPEG = "ffmpeg"
FFPROBE = "ffprobe"
ANCHO_REDUCIDO = 64
ALTO_REDUCIDO = 36
FRECUENCIA_PCM = 16000
VENTANA_ENERGIA_MS = 1.0


def ejecutar(cmd, timeout=300, cwd=None):
    """Ejecuta un proceso y devuelve (codigo, stdout, stderr, error_lanzar)."""
    try:
        r = subprocess.run(
            cmd,
            cwd=cwd,
            capture_output=True,
            text=True,
            encoding="utf-8",
            errors="replace",
            timeout=timeout,
        )
        return r.returncode, r.stdout, r.stderr, None
    except FileNotFoundError:
        return -1, "", "", f"no se encuentra {cmd[0]} en el PATH"
    except subprocess.TimeoutExpired:
        return -1, "", "", f"{cmd[0]} tardo mas de {timeout} s"


def resultado(punto, ok, detalle, datos=None):
    return {"punto": punto, "ok": bool(ok), "detalle": detalle, "datos": datos or {}}


def leer_cajas(ruta):
    """Lee las cajas de primer nivel de un MP4. Devuelve (cajas, error)."""
    cajas = []
    try:
        tam = os.path.getsize(ruta)
        with open(ruta, "rb") as f:
            pos = 0
            while pos < tam:
                if tam - pos < 8:
                    return cajas, f"bytes sueltos al final ({tam - pos})"
                f.seek(pos)
                cab = f.read(8)
                tipo = cab[4:8].decode("latin1")
                tam_caja = int.from_bytes(cab[:4], "big")
                cabecera = 8
                if tam_caja == 1:
                    if tam - pos < 16:
                        return cajas, f"caja {tipo} truncada en la cabecera"
                    grande = f.read(8)
                    tam_caja = int.from_bytes(grande, "big")
                    cabecera = 16
                elif tam_caja == 0:
                    tam_caja = tam - pos
                if tam_caja < cabecera:
                    return cajas, f"caja {tipo} con tamano invalido ({tam_caja})"
                if pos + tam_caja > tam:
                    return (
                        cajas,
                        f"caja {tipo} truncada: declara {tam_caja} bytes, quedan {tam - pos}",
                    )
                cajas.append({"tipo": tipo, "inicio": pos, "tamano": tam_caja})
                pos += tam_caja
    except OSError as e:
        return cajas, f"no se pudo leer el archivo: {e}"
    return cajas, None


def comprobar_moov_mdat(ruta):
    cajas, error = leer_cajas(ruta)
    moov = next((c for c in cajas if c["tipo"] == "moov"), None)
    mdat = next((c for c in cajas if c["tipo"] == "mdat"), None)
    if error:
        extra = ""
        if moov is not None and mdat is not None:
            extra = f" (moov en {moov['inicio']}, mdat en {mdat['inicio']})"
        return resultado("moov_mdat", False, f"{error}{extra}")
    if moov is None or mdat is None:
        faltan = []
        if moov is None:
            faltan.append("moov")
        if mdat is None:
            faltan.append("mdat")
        return resultado("moov_mdat", False, "faltan cajas: " + ", ".join(faltan))
    # El motor deja el índice al final: ponerlo delante obligaría a reescribir el vídeo entero al
    # terminar, y solo sirve para reproducirlo por la red mientras se descarga.
    ok = True
    detalle = f"moov en {moov['inicio']} , mdat en {mdat['inicio']}"
    if not ok:
        detalle = f"moov despues de mdat ({detalle})"
    return resultado("moov_mdat", ok, detalle)


def sondear(ruta):
    codigo, salida, error, fallo = ejecutar(
        [
            FFPROBE,
            "-v",
            "error",
            "-print_format",
            "json",
            "-show_format",
            "-show_streams",
            str(ruta),
        ],
        timeout=60,
    )
    if fallo:
        return None, fallo
    if codigo != 0:
        return None, error.strip() or f"ffprobe termino con codigo {codigo}"
    try:
        datos = json.loads(salida)
    except (ValueError, TypeError) as e:
        return None, f"ffprobe devolvio JSON invalido: {e}"
    if not datos.get("format") or not datos.get("streams"):
        return None, "ffprobe no encontro formato ni pistas"
    return datos, None


def leer_meta_fotogramas(ruta):
    """Lee (pts_time, luma_media) por fotograma del archivo de metadata."""
    fotogramas = []
    if not ruta.exists():
        return fotogramas
    actual = None
    for linea in ruta.read_text(encoding="utf-8", errors="replace").splitlines():
        if linea.startswith("frame:"):
            m = re.search(r"pts_time:(\S+)", linea)
            actual = None
            if m:
                try:
                    actual = float(m.group(1))
                except ValueError:
                    actual = None
            continue
        m = re.search(r"YAVG=([0-9.+-]+)", linea)
        if m and actual is not None:
            try:
                fotogramas.append((actual, float(m.group(1))))
            except ValueError:
                pass
            actual = None
    return fotogramas


def analizar_pasada(ruta, n_audio):
    """Una sola pasada de ffmpeg: video reducido a gris + audio a PCM 16 kHz."""
    with tempfile.TemporaryDirectory(prefix="simplerec_verif_") as td:
        base = Path(td)
        ruta_abs = str(Path(ruta).resolve())
        filtro = (
            f"scale={ANCHO_REDUCIDO}:{ALTO_REDUCIDO}:flags=area,format=gray,"
            "signalstats,metadata=mode=print:key=lavfi.signalstats.YAVG:file=meta.txt"
        )
        cmd = [
            FFMPEG,
            "-hide_banner",
            "-nostdin",
            "-v",
            "error",
            "-i",
            ruta_abs,
            "-map",
            "0:v:0",
            "-vf",
            filtro,
            "-fps_mode",
            "passthrough",
            "-f",
            "null",
            "-",
        ]
        for i in range(n_audio):
            cmd += [
                "-map",
                f"0:a:{i}",
                "-vn",
                "-ac",
                "1",
                "-ar",
                str(FRECUENCIA_PCM),
                "-f",
                "s16le",
                f"audio_{i}.pcm",
            ]
        codigo, _salida, error, fallo = ejecutar(cmd, timeout=300, cwd=td)
        if fallo:
            return -1, fallo, [], []
        fotogramas = leer_meta_fotogramas(base / "meta.txt")
        audios = []
        for i in range(n_audio):
            p = base / f"audio_{i}.pcm"
            datos = p.read_bytes() if p.exists() else b""
            muestras = array.array("h")
            muestras.frombytes(datos[: len(datos) // 2 * 2])
            if sys.byteorder != "little":
                muestras.byteswap()
            audios.append(muestras)
        return codigo, error.strip(), fotogramas, audios


def db(valor):
    if valor <= 0:
        return -120.0
    return 20.0 * math.log10(valor / 32768.0)


def analizar_niveles(muestras):
    n = len(muestras)
    if n == 0:
        return None
    pico = max(max(muestras), -min(muestras))
    suma = 0
    recortes = 0
    for x in muestras:
        suma += x * x
        if x >= 32767 or x <= -32768:
            recortes += 1
    rms = math.sqrt(suma / n)
    return {
        "pico_db": db(pico),
        "rms_db": db(rms),
        "recortes_pct": 100.0 * recortes / n,
        "silencio": db(pico) < -50.0,
        "saturado": (recortes / n) > 0.001,
    }


def detectar_destellos(fotogramas):
    vals = [v for _, v in fotogramas]
    if not vals:
        return [], "no hay fotogramas"
    lo = min(vals)
    hi = max(vals)
    if hi - lo < 30.0:
        return [], f"sin contraste suficiente (luma {lo:.0f}..{hi:.0f})"
    umbral = lo + 0.5 * (hi - lo)
    tiempos = []
    dentro = False
    for t, v in fotogramas:
        brilla = v > umbral
        if brilla and not dentro:
            tiempos.append(t)
        dentro = brilla
    if not tiempos:
        return [], "no se detectan destellos"
    return tiempos, None


def detectar_pitidos(muestras):
    if len(muestras) == 0:
        return []
    win = max(1, int(round(FRECUENCIA_PCM * VENTANA_ENERGIA_MS / 1000.0)))
    n_ventanas = len(muestras) // win
    if n_ventanas == 0:
        return []
    energias = []
    for i in range(n_ventanas):
        base = i * win
        e = 0
        for j in range(base, base + win):
            x = muestras[j]
            e += x * x
        energias.append(e)
    max_e = max(energias)
    if max_e == 0:
        return []
    # El volumen puede cambiar a mitad de prueba: -34 dB respecto al pico, siempre muy por encima
    # del ruido de fondo (la mediana, porque suena una decima parte del tiempo).
    umbral = max(max_e * 0.0004, sorted(energias)[len(energias) // 2] * 30)
    activo = [e >= umbral for e in energias]
    runs = []
    inicio = None
    ultimo = None
    for i, a in enumerate(activo):
        if a:
            if inicio is None:
                inicio = i
            ultimo = i
        elif inicio is not None and i - ultimo > 5:
            runs.append((inicio, ultimo))
            inicio = None
            ultimo = None
    if inicio is not None:
        runs.append((inicio, ultimo))
    eventos = []
    for ini, fin in runs:
        # Un pitido dura bastante mas que un chasquido o ruido de fondo.
        if (fin - ini + 1) * VENTANA_ENERGIA_MS >= 20.0:
            eventos.append(ini * win / FRECUENCIA_PCM)
    return eventos


def comprobar_sincronia(fotogramas, muestras_audio):
    destellos, error_d = detectar_destellos(fotogramas)
    if error_d:
        return resultado("sincronia", False, error_d)
    pitidos = detectar_pitidos(muestras_audio)
    if not pitidos:
        return resultado("sincronia", False, "no se detectan pitidos en el audio")
    # Se emparejan por cercania: uno cortado al principio o al final no invalida los demas.
    pares = [(d, min(pitidos, key=lambda p: abs(p - d))) for d in destellos]
    pares = [(d, p) for d, p in pares if abs(p - d) < 0.4]
    if len(pares) < max(1, len(destellos) - 1, len(pitidos) - 1):
        return resultado(
            "sincronia",
            False,
            f"{len(destellos)} destellos y {len(pitidos)} pitidos (no coinciden)",
            {"destellos": len(destellos), "pitidos": len(pitidos)},
        )
    destellos, pitidos = [d for d, _ in pares], [p for _, p in pares]
    n = len(destellos)
    difs = [(p - d) * 1000.0 for d, p in zip(destellos, pitidos)]
    media = sum(difs) / n
    maxima = max(abs(x) for x in difs)
    if n >= 2:
        tm = sum(destellos) / n
        dm = sum(difs) / n
        num = sum((t - tm) * (x - dm) for t, x in zip(destellos, difs))
        den = sum((t - tm) ** 2 for t in destellos)
        pendiente = num / den if den > 0 else 0.0
        deriva = pendiente * (destellos[-1] - destellos[0])
    else:
        deriva = 0.0
    ok = abs(media) < 45.0 and abs(deriva) < 15.0
    detalle = (
        f"{n} destellos, {n} pitidos; diferencia (pitido - destello) "
        f"media {media:.1f} ms, maxima {maxima:.1f} ms, deriva {deriva:.1f} ms"
    )
    return resultado(
        "sincronia",
        ok,
        detalle,
        {
            "destellos": destellos,
            "pitidos": pitidos,
            "diferencias_ms": difs,
            "media_ms": media,
            "maxima_ms": maxima,
            "deriva_ms": deriva,
        },
    )


def duracion_pista(pista, alternativa=None):
    try:
        return float(pista.get("duration"))
    except (TypeError, ValueError):
        return alternativa


def verificar(ruta, fps=60, tamano="1920x1080", codec="h264", duracion=None,
              tolerancia=0.2, audio=1, sincronia=False, silencio=False):
    """Verifica un archivo y devuelve (lista de resultados, codigo de salida)."""
    resultados = []
    ruta = str(ruta)
    m = re.match(r"^(\d+)x(\d+)$", tamano)
    if not m:
        raise ValueError(f"tamano invalido '{tamano}': usa ANCHOxALTO, por ejemplo 1920x1080")
    ancho_esperado, alto_esperado = int(m.group(1)), int(m.group(2))

    if not os.path.isfile(ruta):
        resultados.append(resultado("contenedor", False, f"no existe el archivo: {ruta}"))
        resultados.append(resultado("moov_mdat", False, "sin archivo que analizar"))
        for punto in ("decodificacion", "codec", "tamano", "pix_fmt", "fotogramas",
                      "duracion", "audio", "niveles_audio"):
            resultados.append(resultado(punto, False, "sin archivo que analizar"))
        if sincronia:
            resultados.append(resultado("sincronia", False, "sin archivo que analizar"))
        return resultados, 1

    info, error_info = sondear(ruta)
    videos = []
    audios_info = []
    if info is not None:
        streams = info.get("streams", [])
        videos = [s for s in streams if s.get("codec_type") == "video"]
        audios_info = [s for s in streams if s.get("codec_type") == "audio"]

    if info is None:
        resultados.append(resultado("contenedor", False, error_info))
    elif not videos:
        resultados.append(resultado("contenedor", False, "MP4 sin pista de video"))
    else:
        formato = info.get("format", {}).get("format_name", "")
        nombres = formato.split(",")
        es_mp4 = any(x in ("mp4", "mov") for x in nombres)
        dur_txt = info.get("format", {}).get("duration", "?")
        if not es_mp4:
            resultados.append(resultado("contenedor", False, f"contenedor no MP4: {formato}"))
        else:
            resultados.append(
                resultado(
                    "contenedor",
                    True,
                    f"MP4 legible, {len(videos)} video, {len(audios_info)} audio, {dur_txt} s",
                )
            )

    # Estructura de cajas: se puede comprobar aunque ffprobe falle.
    resultados.append(comprobar_moov_mdat(ruta))

    if info is None or not videos:
        resultados.append(resultado("decodificacion", False, "no se pudo analizar el archivo"))
        for punto in ("codec", "tamano", "pix_fmt", "fotogramas", "duracion",
                      "audio", "niveles_audio"):
            resultados.append(resultado(punto, False, "contenedor ilegible"))
        if sincronia:
            resultados.append(resultado("sincronia", False, "contenedor ilegible"))
        return resultados, 1

    codigo_ff, err_ff, fotogramas, audios_pcm = analizar_pasada(ruta, len(audios_info))
    if codigo_ff == 0 and not err_ff:
        resultados.append(resultado("decodificacion", True, "ffmpeg -v error sin errores"))
    else:
        detalle = err_ff.splitlines()[0][:200] if err_ff else f"ffmpeg termino con codigo {codigo_ff}"
        if codigo_ff != 0 and err_ff:
            detalle = f"codigo {codigo_ff}: {detalle}"
        resultados.append(resultado("decodificacion", False, detalle))

    v = videos[0]
    v_codec = v.get("codec_name", "?")
    v_tag = v.get("codec_tag_string", "?")
    ok_codec = v_codec == codec
    resultados.append(
        resultado(
            "codec",
            ok_codec,
            f"{v_codec} ({v_tag}); esperado {codec}",
        )
    )

    v_ancho = v.get("width", 0)
    v_alto = v.get("height", 0)
    ok_tam = v_ancho == ancho_esperado and v_alto == alto_esperado
    resultados.append(
        resultado("tamano", ok_tam, f"{v_ancho}x{v_alto}; esperado {ancho_esperado}x{alto_esperado}")
    )

    v_pix = v.get("pix_fmt", "?")
    aceptados = {
        "h264": {"yuv420p", "yuvj420p"},
        "hevc": {"yuv420p", "yuvj420p", "yuv420p10le", "p010le"},
    }[codec]
    ok_pix = v_pix in aceptados
    resultados.append(resultado("pix_fmt", ok_pix, f"{v_pix} (aceptados para {codec}: {', '.join(sorted(aceptados))})"))

    # Fotogramas: huecos y duplicados segun PTS real de la pasada.
    if len(fotogramas) < 2:
        resultados.append(resultado("fotogramas", False, f"solo {len(fotogramas)} fotograma(s) decodificado(s)"))
    else:
        intervalo = 1000.0 / float(fps)
        huecos = []
        duplicados = []
        for (t0, _), (t1, _) in zip(fotogramas, fotogramas[1:]):
            d = (t1 - t0) * 1000.0
            if d > intervalo * 1.25:
                huecos.append(d - intervalo)
            elif d < intervalo * 0.75:
                duplicados.append(intervalo - d)
        max_hueco = max(huecos) if huecos else 0.0
        max_dup = max(duplicados) if duplicados else 0.0
        ok_frames = not huecos and not duplicados
        detalle = (
            f"{len(fotogramas)} fotogramas a {fps} fps; "
            f"huecos: max {max_hueco:.1f} ms ({len(huecos)}); "
            f"duplicados: max {max_dup:.1f} ms ({len(duplicados)})"
        )
        resultados.append(
            resultado(
                "fotogramas",
                ok_frames,
                detalle,
                {
                    "fotogramas": len(fotogramas),
                    "huecos": len(huecos),
                    "max_hueco_ms": max_hueco,
                    "duplicados": len(duplicados),
                    "max_duplicado_ms": max_dup,
                },
            )
        )

    # Duracion de video frente a audio y, si se pide, frente a la esperada.
    v_dur = duracion_pista(v)
    if v_dur is None:
        v_dur = duracion_pista(info.get("format", {}), 0.0)
    a_durs = [duracion_pista(s) for s in audios_info]
    a_durs_validas = [d for d in a_durs if d is not None]
    problemas_dur = []
    if audio > 0 and not audios_info:
        problemas_dur.append("sin pista de audio para comparar")
    if a_durs_validas:
        max_dif = max(abs(v_dur - d) for d in a_durs_validas) * 1000.0
        if max_dif >= 50.0:
            problemas_dur.append(f"video y audio difieren {max_dif:.1f} ms (max 50 ms)")
    detalle_dur = f"video {v_dur:.3f} s"
    if a_durs_validas:
        dif_ms = max(abs(v_dur - d) for d in a_durs_validas) * 1000.0
        detalle_dur += f", audio {a_durs_validas[0]:.3f} s (dif {dif_ms:.1f} ms)"
    elif not audios_info:
        detalle_dur += ", sin audio"
    if duracion is not None:
        dif_esperada = abs(v_dur - duracion)
        detalle_dur += f"; esperado {duracion:.3f} +/- {tolerancia:.3f} s"
        if dif_esperada > tolerancia:
            problemas_dur.append(
                f"duracion {v_dur:.3f} s fuera de {duracion:.3f} +/- {tolerancia:.3f} s"
            )
    if problemas_dur:
        detalle_dur = "; ".join(problemas_dur) + " | " + detalle_dur
    resultados.append(resultado("duracion", not problemas_dur, detalle_dur))

    # Pistas de audio esperadas.
    ok_pistas = len(audios_info) == audio
    resultados.append(
        resultado(
            "audio",
            ok_pistas,
            f"{len(audios_info)} pista(s) de audio; esperadas {audio}",
        )
    )

    # Niveles de audio por pista.
    if not audios_pcm:
        ok_niv = audio == 0
        detalle_niv = "sin pista de audio (no aplica)" if audio == 0 else "sin pista de audio"
        resultados.append(resultado("niveles_audio", ok_niv, detalle_niv))
    else:
        partes = []
        problemas_niv = []
        for i, muestras in enumerate(audios_pcm):
            niveles = analizar_niveles(muestras)
            if niveles is None:
                problemas_niv.append(f"pista {i + 1}: sin muestras")
                partes.append(f"pista {i + 1}: sin muestras")
                continue
            parte = (
                f"pista {i + 1}: pico {niveles['pico_db']:.1f} dBFS, "
                f"rms {niveles['rms_db']:.1f} dBFS, recortes {niveles['recortes_pct']:.2f}%"
            )
            partes.append(parte)
            if niveles["silencio"] and not silencio:
                problemas_niv.append(f"pista {i + 1}: en silencio")
            if niveles["saturado"]:
                problemas_niv.append(f"pista {i + 1}: saturada")
        detalle_niv = "; ".join(partes)
        if problemas_niv:
            detalle_niv = ", ".join(problemas_niv) + " | " + detalle_niv
        resultados.append(resultado("niveles_audio", not problemas_niv, detalle_niv))

    if sincronia:
        if not audios_pcm:
            resultados.append(resultado("sincronia", False, "sin pista de audio para medir pitidos"))
        else:
            resultados.append(comprobar_sincronia(fotogramas, audios_pcm[0]))

    codigo = 0 if all(r["ok"] for r in resultados) else 1
    return resultados, codigo


def _ffmpeg_generar(cmd, timeout=120):
    codigo, _salida, error, fallo = ejecutar(
        [FFMPEG, "-y", "-hide_banner", "-loglevel", "error"] + cmd, timeout=timeout
    )
    if fallo:
        raise RuntimeError(fallo)
    if codigo != 0:
        raise RuntimeError(f"ffmpeg fallo ({codigo}): {error.strip()[:300]}")


def _expresion_video(ancho, alto, fps, dur, con_hueco=False):
    filtro = (
        f"color=c=black:s={ancho}x{alto}:r={fps}:d={dur},"
        "drawbox=x=0:y=0:w=iw:h=ih:color=white:t=fill:"
        "enable='lt(mod(t\\,1)\\,0.1)'"
    )
    if con_hueco:
        filtro += ",select='not(gte(t\\,2)*lt(t\\,2.5))'"
    return filtro


def _expresion_audio(dur, periodo=1.0, desfase=0.0):
    if desfase:
        cond = f"lt(mod(t-{desfase}\\,{periodo})\\,0.1)"
    else:
        cond = f"lt(mod(t\\,{periodo})\\,0.1)"
    return f"aevalsrc=0.5*sin(2*PI*1000*t)*{cond}:s=48000:d={dur}"


def _generar_caso(ruta, ancho=640, alto=360, fps=60, dur=5.0, *, con_hueco=False,
                  periodo_audio=1.0, desfase_audio=0.0, solo_video=False):
    cmd = [
        "-f", "lavfi", "-i", _expresion_video(ancho, alto, fps, dur, con_hueco),
    ]
    if not solo_video:
        cmd += [
            "-f", "lavfi", "-i",
            _expresion_audio(dur, periodo_audio, desfase_audio),
        ]
    cmd += [
        "-c:v", "libx264", "-preset", "ultrafast", "-crf", "18",
        "-pix_fmt", "yuv420p", "-g", str(fps),
    ]
    if con_hueco:
        cmd += ["-fps_mode", "passthrough"]
    if not solo_video:
        cmd += ["-c:a", "aac", "-b:a", "128k", "-ac", "2", "-ar", "48000"]
    cmd += ["-t", str(dur), "-movflags", "+faststart", str(ruta)]
    _ffmpeg_generar(cmd)


def _buscar(resultados, punto):
    return next((r for r in resultados if r["punto"] == punto), None)


def autoprueba():
    """Genera casos buenos y malos con ffmpeg y comprueba que se detectan."""
    inicio = time.monotonic()
    fallos = []
    casos = []

    def anotar(nombre, ok, detalle):
        if not ok:
            fallos.append(f"{nombre}: {detalle}")
        casos.append((nombre, ok))
        print(f"{'OK   ' if ok else 'FALLO'} autoprueba/{nombre}: {detalle}")

    try:
        with tempfile.TemporaryDirectory(prefix="simplerec_autoprueba_") as td:
            base = Path(td)
            comun = dict(fps=60, tamano="640x360", codec="h264", duracion=5.0,
                         tolerancia=0.2, audio=1)

            # 1. Caso bueno: todo debe salir OK y la sincronia debe ser ~0.
            bueno = base / "bueno.mp4"
            _generar_caso(bueno)
            res, cod = verificar(str(bueno), sincronia=True, **comun)
            sync = _buscar(res, "sincronia")
            frames = _buscar(res, "fotogramas")
            todo_ok = cod == 0 and all(r["ok"] for r in res)
            d = sync["datos"] if sync else {}
            cerca = (
                sync is not None and sync["ok"] and abs(d.get("media_ms", 999)) < 5
                and abs(d.get("deriva_ms", 999)) < 5
                and frames is not None and frames["datos"].get("huecos") == 0
                and frames["datos"].get("duplicados") == 0
            )
            anotar(
                "bueno",
                todo_ok and cerca,
                f"codigo {cod}, media {d.get('media_ms', 0):.1f} ms, "
                f"deriva {d.get('deriva_ms', 0):.1f} ms",
            )

            # 2. Desfase conocido de 80 ms: el audio va 80 ms tarde.
            desfase = base / "desfase80.mp4"
            _generar_caso(desfase, desfase_audio=0.08)
            res, cod = verificar(str(desfase), sincronia=True, **comun)
            sync = _buscar(res, "sincronia")
            d = sync["datos"] if sync else {}
            ok = (
                cod == 1 and sync is not None and not sync["ok"]
                and abs(d.get("media_ms", 999) - 80.0) <= 4.0
                and abs(d.get("deriva_ms", 999)) <= 5.0
            )
            anotar(
                "desfase80",
                ok,
                f"codigo {cod}, media {d.get('media_ms', 0):.1f} ms (esperada 80), "
                f"deriva {d.get('deriva_ms', 0):.1f} ms",
            )

            # 3. Deriva: pitidos cada 1.01 s; diferencias 0..40 ms, media ~20, deriva ~40.
            deriva = base / "deriva.mp4"
            _generar_caso(deriva, periodo_audio=1.01)
            res, cod = verificar(str(deriva), sincronia=True, **comun)
            sync = _buscar(res, "sincronia")
            d = sync["datos"] if sync else {}
            ok = (
                cod == 1 and sync is not None and not sync["ok"]
                and abs(d.get("media_ms", 999) - 20.0) <= 5.0
                and abs(d.get("media_ms", 999)) < 45.0
                and abs(d.get("deriva_ms", 999) - 40.0) <= 8.0
                and abs(d.get("deriva_ms", 0)) >= 15.0
            )
            anotar(
                "deriva",
                ok,
                f"codigo {cod}, media {d.get('media_ms', 0):.1f} ms (esperada 20), "
                f"deriva {d.get('deriva_ms', 0):.1f} ms (esperada 40)",
            )

            # 4. Hueco de fotogramas: se quitan 0.5 s de video entre t=2 y t=2.5.
            hueco = base / "hueco.mp4"
            _generar_caso(hueco, con_hueco=True)
            res, cod = verificar(str(hueco), sincronia=False, **comun)
            frames = _buscar(res, "fotogramas")
            d = frames["datos"] if frames else {}
            ok = (
                cod == 1 and frames is not None and not frames["ok"]
                and d.get("huecos") == 1
                and abs(d.get("max_hueco_ms", 999) - 500.0) <= 2.0
                and d.get("duplicados") == 0
            )
            anotar(
                "hueco",
                ok,
                f"codigo {cod}, huecos {d.get('huecos')} de "
                f"{d.get('max_hueco_ms', 0):.1f} ms (esperado 500), "
                f"duplicados {d.get('duplicados')}",
            )

            # 5. Sin audio: con una pista esperada debe fallar.
            sin_audio = base / "sin_audio.mp4"
            _generar_caso(sin_audio, solo_video=True)
            res, cod = verificar(str(sin_audio), sincronia=False, **comun)
            pistas = _buscar(res, "audio")
            niveles = _buscar(res, "niveles_audio")
            ok = (
                cod == 1 and pistas is not None and not pistas["ok"]
                and "0 pista(s)" in pistas["detalle"]
                and niveles is not None and not niveles["ok"]
            )
            anotar("sin_audio", ok, f"codigo {cod}, {pistas['detalle'] if pistas else 'sin dato'}")

            # 6. Truncado: cortar el final del mdat de un archivo bueno.
            datos = bueno.read_bytes()
            truncado = base / "truncado.mp4"
            truncado.write_bytes(datos[: int(len(datos) * 0.6)])
            res, cod = verificar(str(truncado), sincronia=False, **comun)
            estructura = _buscar(res, "moov_mdat")
            ok = (
                cod == 1 and estructura is not None and not estructura["ok"]
                and "truncad" in estructura["detalle"].lower()
            )
            anotar(
                "truncado",
                ok,
                f"codigo {cod}, {estructura['detalle'] if estructura else 'sin dato'}",
            )

            # 7. Expectativas erroneas sobre el bueno: codec, tamano, fps y audio.
            res, cod = verificar(
                str(bueno), fps=30, tamano="1280x720", codec="hevc",
                duracion=4.0, tolerancia=0.2, audio=2, sincronia=False,
            )
            malos = ["codec", "tamano", "fotogramas", "duracion", "audio"]
            detectados = all(
                (r := _buscar(res, p)) is not None and not r["ok"] for p in malos
            )
            anotar(
                "expectativas",
                cod == 1 and detectados,
                f"codigo {cod}, fallan {', '.join(malos)}",
            )
    except Exception as e:  # noqa: BLE001 - la autoprueba debe terminar con un FALLO claro
        anotar("ejecucion", False, f"{type(e).__name__}: {e}")

    segundos = time.monotonic() - inicio
    todo = not fallos
    print(
        f"AUTOPRUEBA {'OK' if todo else 'FALLO'}: {len(casos) - len(fallos)}/{len(casos)} "
        f"casos en {segundos:.1f} s"
    )
    for f in fallos:
        print(f"  fallo -> {f}")
    return 0 if todo else 1


def main():
    p = argparse.ArgumentParser(description="Verifica una grabacion MP4 de SimpleRec.")
    p.add_argument("archivo", nargs="?", help="archivo .mp4 a verificar")
    p.add_argument("--fps", type=int, default=60, help="fps esperados (por defecto 60)")
    p.add_argument("--tamano", default="1920x1080", help="tamano esperado ANCHOxALTO (por defecto 1920x1080)")
    p.add_argument("--codec", choices=["h264", "hevc"], default="h264", help="codec esperado (por defecto h264)")
    p.add_argument("--duracion", type=float, default=None, help="duracion de video esperada en segundos")
    p.add_argument("--tolerancia", type=float, default=0.2, help="tolerancia de duracion en segundos (por defecto 0.2)")
    p.add_argument("--audio", type=int, default=1, metavar="N_PISTAS", help="pistas de audio esperadas (por defecto 1)")
    p.add_argument("--sincronia", action="store_true", help="medir destellos y pitidos y su desfase")
    p.add_argument("--silencio", action="store_true", help="no exigir que suene algo")
    p.add_argument("--autoprueba", action="store_true", help="generar casos con ffmpeg y comprobar el verificador")
    args = p.parse_args()

    if args.autoprueba:
        if args.archivo:
            p.error("con --autoprueba no se indica archivo")
        sys.exit(autoprueba())
    if not args.archivo:
        p.error("falta el archivo .mp4 (o usa --autoprueba)")
    if args.fps <= 0:
        p.error("--fps debe ser positivo")
    if args.audio < 0:
        p.error("--audio no puede ser negativo")
    if args.duracion is not None and args.duracion <= 0:
        p.error("--duracion debe ser positiva")
    if args.tolerancia < 0:
        p.error("--tolerancia no puede ser negativa")

    try:
        resultados, codigo = verificar(
            args.archivo,
            fps=args.fps,
            tamano=args.tamano,
            codec=args.codec,
            duracion=args.duracion,
            tolerancia=args.tolerancia,
            audio=args.audio,
            sincronia=args.sincronia, silencio=args.silencio)
    except ValueError as e:
        p.error(str(e))
    for r in resultados:
        print(f"{'OK   ' if r['ok'] else 'FALLO'} {r['punto']}: {r['detalle']}")
    sys.exit(codigo)


if __name__ == "__main__":
    main()
