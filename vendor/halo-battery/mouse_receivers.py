"""无线鼠标接收器的 HID 电量查询。"""

from time import sleep

import hid

from providers.base import DeviceStatus, Provider
from providers import compx


_RAPOO_REPORT_ID = 0xBA
_RAPOO_REPORT_LEN = 32
_RAPOO_CONNECTIONS = (0x00, 0xA5, 0x02)


def _rapoo_battery(report):
    data = bytes(report)
    # Windows 可能返回去掉报告 ID 的载荷，保留 ID 的驱动也用同一布局。
    if data[:1] == bytes([_RAPOO_REPORT_ID]):
        data = data[1:]
    if len(data) < 3 or data[0] != 1 or data[1] not in (1, 2) or data[2] > 100:
        return None
    return data[2], data[1] == 2


def _read_compx(device, caps):
    size = compx.PAYLOAD_LEN
    if caps["output"] != size or caps["input"] < size:
        return None
    for _ in range(compx.READ_ATTEMPTS):
        if not device.read(size, 15):
            break
    query = bytes(compx.make_request())
    if device.write(query) != size:
        return None
    for _ in range(compx.READ_ATTEMPTS):
        report = bytes(device.read(size, compx.READ_TIMEOUT_MS))
        if not report:
            break
        if len(report) != size or report == query:
            continue
        if (reading := compx.parse_power(report)) is not None:
            level, charging = reading
            return level, charging if report[compx.POWER_INDEX] in (0, 1) else None
    return None


def _poll_mouse(vid, pid, matches_channel, source, label, read):
    # 现有 Gateway 负责核对 USB 物理父实例。这里只接受实测的接口和用途。
    paths = [row["path"] for row in hid.enumerate(vid, pid)
             if (row["vendor_id"], row["product_id"], row["interface_number"]) == (vid, pid, 1)
             and matches_channel(row)]
    if len(paths) != 1:
        return []
    device = hid.device()
    try:
        device.open_path(paths[0])
        reading = read(device, device.get_report_lengths())
    except (OSError, ValueError):
        return []
    finally:
        try:
            device.close()
        except OSError:
            pass
    if reading is None:
        return []
    level, charging = reading
    return [DeviceStatus(source, label, level, bool(charging), source=source, kind="mouse",
                         charging_known=charging is not None)]


class RapooVt9AirProvider(Provider):
    name = "rapoo_vt9_air"

    def __init__(self):
        self._connection = _RAPOO_CONNECTIONS[0]

    def _read(self, device, caps):
        if (caps["input"], caps["output"]) != (_RAPOO_REPORT_LEN, _RAPOO_REPORT_LEN):
            return None
        connections = [self._connection, *(c for c in _RAPOO_CONNECTIONS if c != self._connection)]
        # 本轮失败后下次换一个起点；只有收到有效电量才优先复用命中的连接。
        self._connection = _RAPOO_CONNECTIONS[(_RAPOO_CONNECTIONS.index(self._connection) + 1)
                                              % len(_RAPOO_CONNECTIONS)]
        index = 0
        for _ in range(6):
            connection = connections[index]
            query = bytes((_RAPOO_REPORT_ID, connection, 0xAA, 0)) + bytes(_RAPOO_REPORT_LEN - 4)
            if device.write(query) != _RAPOO_REPORT_LEN:
                return None
            states = set()
            for _ in range(4):
                sleep(0.03)
                try:
                    report = device.get_input_report(_RAPOO_REPORT_ID, _RAPOO_REPORT_LEN)
                except TimeoutError:
                    return None
                except OSError:
                    continue
                if (reading := _rapoo_battery(report)) is not None:
                    self._connection = connection
                    return reading
                if report:
                    states.add(bytes(report).removeprefix(b"\xBA")[:2])
            # #432 中未选中的连接返回 00 00；02 00 表示设备忙，保留当前连接重试。
            if states == {b"\x00\x00"}:
                index += 1
                if index == len(connections):
                    break
        return None

    def poll(self):
        return _poll_mouse(
            0x24AE, 0x1200,
            lambda row: (row["usage_page"], row["usage"]) == (0xFF00, 0x000E)
            and (row.get("vt9_air_report_verified") is True
                 or (row.get("product_string") or "").strip().casefold() == "rapoo gaming device"),
            self.name, "雷柏 VT9 Air", self._read,
        )


class VgnF1MobaProvider(Provider):
    name = "vgn_f1_moba"

    def poll(self):
        # https://github.com/wushuai0802/myfinder-device-battery/issues/592
        return _poll_mouse(
            0x3554, 0xF503,
            lambda row: (row["usage_page"], row["usage"]) == compx.CONTROL_USAGE
            and (row.get("product_string") or "").strip().casefold() == "vgn mouse 2.4g receiver",
            self.name, "VGN 蜻蜓 F1 MOBA", _read_compx,
        )


class AtkNanoReceiverProvider(Provider):
    name = "atk_nano_receiver"

    def poll(self):
        # ATK HUB 3.2.34 将 11FE 列为 8K Nano-L。Windows 将接口拆成独立集合，
        # 只用报告描述符确认能收发 CompX 0x08 的集合。
        # https://github.com/papelblume/atk-tool-plus/blob/main/registry.go
        return _poll_mouse(
            0x373B, 0x11FE, lambda row: row.get("atk_nano_report_verified") is True,
            self.name, "ATK 8K Nano-L", _read_compx,
        )
