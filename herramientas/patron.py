#!/usr/bin/env python3
"""Genera y reproduce el patron de sincronia de SimpleRec.

Una ventanita de 160x90 en una esquina que pasa de gris oscuro a gris medio 100 ms cada segundo,
con un tono de 1 kHz casi inaudible en el mismo instante. NUNCA a pantalla completa ni con blanco:
los destellos son molestos y peligrosos para personas fotosensibles.

Uso: patron.py --segundos N --solo-generar
     patron.py --segundos N --autorizado     (solo si el usuario lo ha permitido en ese momento)
Se graba con la region 40,40,160,90.
"""

import argparse
import os
import subprocess
import sys
from pathlib import Path

FFMPEG = "ffmpeg"
FFPLAY = "ffplay"
ANCHO = 160
ALTO = 90
FPS = 60
DURACION_DESTELLO = 0.1
AMPLITUD_PITIDO = 0.01


def ruta_patron(segundos):
    raiz = Path(__file__).resolve().parent.parent
    return raiz / "pruebas" / f"patron_suave_{segundos}s.mp4"


def generar_patron(segundos, ruta=None):
    """Genera el patron si no existe ya. Devuelve (ruta, generado_ahora)."""
    if ruta is None:
        ruta = ruta_patron(segundos)
    ruta = Path(ruta)
    if ruta.exists() and ruta.stat().st_size > 0:
        return ruta, False
    if segundos <= 0:
        raise ValueError("--segundos debe ser un entero positivo")
    ruta.parent.mkdir(parents=True, exist_ok=True)
    temporal = ruta.with_name(f".{ruta.stem}_tmp_{os.getpid()}{ruta.suffix}")
    filtro_video = (
        f"color=c=0x2a2a2a:s={ANCHO}x{ALTO}:r={FPS}:d={segundos},"
        "drawbox=x=0:y=0:w=iw:h=ih:color=0x505050:t=fill:"
        f"enable='lt(mod(t\\,1)\\,{DURACION_DESTELLO})'"
    )
    filtro_audio = (
        f"aevalsrc={AMPLITUD_PITIDO}*sin(2*PI*1000*t)*"
        f"lt(mod(t\\,1)\\,{DURACION_DESTELLO}):s=48000:d={segundos}"
    )
    cmd = [
        FFMPEG,
        "-y",
        "-hide_banner",
        "-loglevel",
        "error",
        "-f",
        "lavfi",
        "-i",
        filtro_video,
        "-f",
        "lavfi",
        "-i",
        filtro_audio,
        "-c:v",
        "libx264",
        "-preset",
        "ultrafast",
        "-crf",
        "18",
        "-pix_fmt",
        "yuv420p",
        "-g",
        str(FPS),
        "-c:a",
        "aac",
        "-b:a",
        "160k",
        "-ac",
        "2",
        "-ar",
        "48000",
        "-movflags",
        "+faststart",
        "-t",
        str(segundos),
        str(temporal),
    ]
    try:
        r = subprocess.run(cmd, capture_output=True, text=True, encoding="utf-8", errors="replace")
    except FileNotFoundError:
        raise RuntimeError(f"no se encuentra {FFMPEG} en el PATH")
    if r.returncode != 0:
        if temporal.exists():
            temporal.unlink()
        raise RuntimeError(f"ffmpeg fallo generando el patron: {r.stderr.strip()[:400]}")
    os.replace(temporal, ruta)
    return ruta, True


def reproducir(ruta):
    cmd = [
        FFPLAY,
        "-hide_banner",
        "-loglevel",
        "error",
        "-noborder", "-alwaysontop", "-left", "40", "-top", "40", "-x", str(ANCHO), "-y", str(ALTO),
        "-autoexit",
        "-window_title",
        "Patron SimpleRec",
        str(ruta),
    ]
    try:
        return subprocess.run(cmd).returncode
    except FileNotFoundError:
        raise RuntimeError(f"no se encuentra {FFPLAY} en el PATH")


def main():
    p = argparse.ArgumentParser(description="Genera y reproduce el patron de sincronia.")
    p.add_argument("--segundos", type=int, required=True, help="duracion del patron en segundos")
    p.add_argument(
        "--solo-generar",
        action="store_true",
        help="genera el MP4 en pruebas/ pero no abre ffplay",
    )
    p.add_argument("--autorizado", action="store_true", help="el usuario ha permitido reproducirlo ahora")
    args = p.parse_args()
    if not (args.solo_generar or args.autorizado):
        p.error("reproducirlo parpadea y suena: hace falta permiso del usuario (--autorizado)")
    if args.segundos <= 0:
        p.error("--segundos debe ser un entero positivo")
    try:
        ruta, generado = generar_patron(args.segundos)
    except (ValueError, RuntimeError) as e:
        print(f"error: {e}", file=sys.stderr)
        sys.exit(1)
    if generado:
        print(f"Patron generado: {ruta}")
    else:
        print(f"Patron ya existente: {ruta}")
    if args.solo_generar:
        return 0
    try:
        return reproducir(ruta)
    except RuntimeError as e:
        print(f"error: {e}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main())
