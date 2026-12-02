#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later

from pathlib import Path

exec(compile(Path(__file__).with_suffix(".py").read_text(), __file__, "exec"))
