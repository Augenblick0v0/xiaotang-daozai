"""读取 `3151:5007` 共用 2.4G 接收器的电量。

怒喵 Infinity.100 在接口 2 使用 0 号 Feature 报告查询基座状态。
Windows 传输保留报告头，实机载荷以 `00 00 <电量>` 开头。
https://github.com/TheMasterDingo/aminf-cli/blob/main/tests/fixtures/100-dongle.json
https://github.com/HeyOkay/HaloBattery/issues/72

AJAZZ AJ159 APEX 的同 ID 接收器沿用原上游 0x05 读法。
两个读法都只显示鼠标电量，充电状态保持未知。
"""
from __future__ import annotations

import time
from typing import List, Optional, Tuple

try:
    import hid
except ImportError:              # pragma: no cover
    hid = None

from . import hidlist
from .base import DeviceStatus, Provider, hexdump, log

VID = 0x3151
PID = 0x5007
NAME = "AM Infinity 8K Mouse"
SHARED_NAME = "3151:5007 2.4G 鼠标接收器"

CONTROL_USAGE_PAGE = 0xFFFF      # the control collection: usage page 0xFFFF ...
CONTROL_USAGE = 0x02             # ... and usage 0x02 (interface 2 / MI_02 in the reference)

STATUS_REPORT_ID = 0x05          # the vendor status report the charge rides in
STATUS_POLL_OPCODE = 0xF7        # the vendor's ~1 Hz status poll, zero payload
POLL_LENGTHS = (65, 67)          # the app sends 65; the hardware probe tries both
SETTLE_S = 0.03                  # one 2.4G round-trip is enough from cold
ASLEEP_KEEP = 300                # s, as in the other receiver providers


def control_collection(ifaces: List[dict]) -> Optional[dict]:
    """The one collection the status poll may go to: usage page 0xFFFF, usage 0x02."""
    for d in ifaces:
        if d.get("usage_page") == CONTROL_USAGE_PAGE and d.get("usage") == CONTROL_USAGE:
            return d
    return None


def parse_charge(frame) -> Optional[int]:
    """Charge percent from a status report, or None when there is no usable value.

    Windows hidapi keeps the requested report id at index 0 (`05 00 00 64 ...`,
    charge at byte 3); an unnumbered Linux read has no id prefix (charge at
    byte 2). The bytes between the id and the charge are zero padding - a
    non-zero there is junk a wireless reconnect can return and is refused. A
    charge of 0 means the link is not up yet.
    """
    if not frame or len(frame) < 4:
        return None
    charge_index = 3 if frame[0] == STATUS_REPORT_ID else 2
    for i in range(1, charge_index):
        if frame[i] != 0:
            return None
    charge = frame[charge_index]
    if not 0 < charge <= 100:
        return None
    return charge


def parse_infinity_charge(frame) -> Optional[int]:
    if frame and len(frame) == 65 and bytes(frame[:3]) == b"\0\0\0" and 0 < frame[3] <= 100:
        return frame[3]
    return None


class AmInfinityProvider(Provider):
    name = "am_infinity"

    def __init__(self):
        self._diag: List[str] = []
        self._last: Optional[Tuple[int, float]] = None    # (charge, when)

    def _read(self, path: bytes, infinity: bool) -> Optional[int]:
        dev = hid.device()
        try:
            dev.open_path(path)
        except (OSError, IOError) as e:
            self._diag.append(f"    open: {e}")
            return None
        try:
            lengths = (65,) if infinity else POLL_LENGTHS
            report = 0 if infinity else STATUS_REPORT_ID
            for length in lengths:
                poll = [0x00, STATUS_POLL_OPCODE] + [0x00] * (length - 2)
                try:
                    if dev.send_feature_report(poll) != length:
                        continue
                except (OSError, ValueError) as e:
                    self._diag.append(f"    send (len={length}): {e}")
                    continue
                time.sleep(SETTLE_S)
                try:
                    resp = dev.get_feature_report(report, 65)
                except (OSError, ValueError):
                    continue
                charge = parse_infinity_charge(resp) if infinity else parse_charge(resp)
                if charge is not None:
                    self._diag.append(f"    reply: {hexdump(resp, 10)}")
                    return charge
            self._diag.append("    no charge in the status report (mouse off or "
                              "asleep, or the 2.4G link is not up)")
            return None
        finally:
            try:
                dev.close()
            except Exception:
                pass

    def poll(self) -> List[DeviceStatus]:
        self._diag = []
        if hid is None:
            return []
        try:
            infos = hidlist.enumerate(VID)
        except Exception as e:  # pragma: no cover
            log.warning("hid.enumerate(am_infinity): %s", e)
            return []
        ifaces = [d for d in infos if d.get("product_id") == PID]
        if not ifaces:
            return []
        self._diag.append(f"[AM Infinity] pid={PID:04x} "
                          f"'{(ifaces[0].get('product_string') or '').strip()}'")

        infinity = any((row.get("product_string") or "").strip().casefold() == NAME.casefold()
                       for row in ifaces)
        name = NAME if infinity else SHARED_NAME
        d = control_collection([row for row in ifaces
                                if not infinity or row.get("interface_number") == 2])
        if d is None:
            self._diag.append(f"  no {CONTROL_USAGE_PAGE:04x}:{CONTROL_USAGE:04x} "
                              f"collection: nothing sent")
        else:
            self._diag.append(f"  iface={d.get('interface_number')} usage="
                              f"{d.get('usage_page', 0):04x}:{d.get('usage', 0):04x}")
            charge = self._read(d["path"], infinity)
            if charge is not None:
                self._last = (charge, time.time())
                return [DeviceStatus("am_infinity", name, charge, False, True,
                                     "am_infinity", kind="mouse", charging_known=False)]

        # Silent receiver: it cannot tell a sleeping mouse from a switched-off
        # one, so the last value stays (greyed out) for a while, then the icon
        # is hidden and comes back with the next reading.
        if self._last and time.time() - self._last[1] < ASLEEP_KEEP:
            return [DeviceStatus("am_infinity", name, self._last[0], False, False,
                                 "am_infinity", kind="mouse", charging_known=False)]
        return []

    def diagnostics(self) -> List[str]:
        return list(self._diag)
