#!/usr/bin/env python3
"""Measure how far a render is from a reference.

    SPINDLE_QUALITY=512x4 spindle render --size 960x540 --out ref.png
    spindle render --size 960x540 --quality preview --out a.png
    scripts/noise.py ref.png a.png [b.png ...]

Prints, for each picture after the first, its root mean square error
against the first in eight-bit levels, the error only one pixel in a
hundred exceeds, and how much brighter or darker it is overall. The first
two are noise and blur together; the last is bias, and should be near zero.

A reference is only as good as its samples, and past a few hundred passes
the half-float running mean stops improving. For a better one, average
several references in an image editor, or in numpy.
"""
import sys

import numpy as np
from PIL import Image


def load(path):
    return np.asarray(Image.open(path).convert("RGB")).astype(np.float64)


def main():
    if len(sys.argv) < 3:
        sys.exit(__doc__)
    ref = load(sys.argv[1])
    for path in sys.argv[2:]:
        diff = load(path) - ref
        rmse = np.sqrt((diff**2).mean())
        print(f"{path}: rmse {rmse:.3f}  p99 {np.percentile(np.abs(diff), 99):.1f}  brightness {diff.mean():+.3f}")


if __name__ == "__main__":
    main()
