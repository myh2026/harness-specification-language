# SPDX-FileCopyrightText: 2026 HSL/DHV contributors
# SPDX-License-Identifier: MIT
"""``python -m hq`` 的入口薄层（逻辑全在 ``hq.cli``，便于覆盖率统计与测试）."""

from hq.cli import main

raise SystemExit(main())
