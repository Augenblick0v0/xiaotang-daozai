"""读取有明确 HID 接口及电量协议的 USB 无线设备。"""

import time

import hid

from providers import attackshark_x66, compx, mchose
from providers.base import DeviceStatus, Provider


class _VerifiedReceiverProvider(Provider):
    usage = None
    interfaces = None
    identity_string = None
    report_proof = None
    approximate = False
    confirmed_identity = False

    def matches(self, row):
        if ((row.get("vendor_id"), row.get("product_id")) != self.receiver
                or (self.usage is not None and (row.get("usage_page"), row.get("usage")) != self.usage)
                or (self.interfaces is not None and row.get("interface_number") not in self.interfaces)
                or (self.report_proof is not None and row.get(self.report_proof) is not True)):
            return False
        if self.identity_string is not None:
            key, expected = self.identity_string
            return (row.get(key) or "").strip().casefold() == expected
        return True

    def poll(self):
        rows = [row for row in hid.enumerate(*self.receiver) if self.matches(row)]
        if len(rows) != 1:
            return []

        row = rows[0]
        device = hid.device()
        try:
            device.open_path(row["path"])
            caps = device.get_report_lengths()
            lengths = zip(("input", "output", "feature"), self.report_lengths)
            if any(expected is not None and caps[key] != expected for key, expected in lengths):
                return []
            sample = self.read_selected_collection(device, row)
        except OSError:
            return []
        finally:
            device.close()

        if sample is None:
            return []
        level, charging = sample
        return [DeviceStatus(self.name, self.device_name, level=level, charging=charging is True,
                             source=self.name, kind=self.kind, charging_known=charging is not None,
                             approx=f"about {level}%" if self.approximate and level is not None else "",
                             ui_params={"daozai_identity_confirmed": True} if self.confirmed_identity else {})]

    def read_selected_collection(self, device, _row):
        return self.read_battery(device)


def _read_interrupt_battery(device, request, decode, *, drain_reports=4, max_reports=8, timeout=0.30):
    # 先清掉已经排队的旧报告，不等待后续异步报告。
    device.set_nonblocking(True)
    for _ in range(drain_reports):
        if not device.read(len(request), 0):
            break
    else:
        return None
    device.set_nonblocking(False)
    if device.write(request) != len(request):
        return None
    deadline = time.monotonic() + timeout
    for _ in range(max_reports):
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            return None
        reply = bytes(device.read(len(request), max(1, int(remaining * 1000))))
        if not reply:
            return None
        sample = decode(reply)
        if sample is not None:
            return sample
    return None


def _decode_l8_max(reply):
    if len(reply) != 64 or not reply.startswith(b"\xA1\x02\x04\x01\x00\x38"):
        return None

    # 按本体 ID、ASCII 序列号和固定长度记录的边界解析，避免在值中搜索电量标记。
    payload = reply[6:]
    offset = 0
    identified = False
    level = None
    while offset < len(payload):
        marker = payload[offset:offset + 2]
        offset += 2
        if marker == b"\x02\x11":
            if identified or payload[offset:offset + 4] != b"\x43\x00\x9B\x36":
                return None
            identified = True
            offset += 4
        elif marker == b"\x02\x13":
            start = offset
            while offset < len(payload) and 0x20 <= payload[offset] <= 0x7E:
                offset += 1
            if start == offset:
                return None
            if offset < len(payload) and payload[offset] == 0:
                offset += 1
        elif marker in (b"\x02\x25", b"\x02\x26"):
            if offset == len(payload):
                return None
            if marker == b"\x02\x25":
                if level is not None or payload[offset] > 100:
                    return None
                level = payload[offset]
            offset += 1
        else:
            # 未知记录无法安全跳过。此前已解析的字段仍有明确边界。
            break
    return (level, None) if identified and level is not None else None


class MachenikeL8MaxProvider(_VerifiedReceiverProvider):
    # 设备持有者实测命令和本体标识。
    # https://github.com/Renly1994/xiaotang-daozai/issues/267#issuecomment-7179894023
    name = "machenike_l8_max"
    device_name = "机械师 L8 Max"
    kind = "mouse"
    receiver = (0x369B, 0x0044)
    identity_string = ("product_string", "l8 max")
    usage = (0xFFA0, 0x0002)
    # Windows 单接口设备的 HID 路径可能省略 MI_00。
    interfaces = (0, -1)
    report_lengths = (64, 64, None)

    def read_battery(self, device):
        return _read_interrupt_battery(device, b"\xA0\x02" + bytes(62), _decode_l8_max)


def _decode_dragonfly_3_pro(reply):
    # HID 传输层已去掉无编号输入报告的 Windows 前导零。
    if (len(reply) == 64 and reply.startswith(b"\xAA\x30\xA5\x2E")
            and 1 <= reply[8] <= 100 and reply[9] == 0):
        return reply[8], False
    return None


class VgnDragonfly3ProProvider(_VerifiedReceiverProvider):
    # Windows 11 真机的单条电量查询及 74% 回包。
    # https://github.com/ferloom/Wireless-Device-Battery-Monitor/issues/272
    name = "vgn_dragonfly_3_pro"
    device_name = "VGN 蜻蜓 3 Pro"
    kind = "mouse"
    receiver = (0x391D, 0x1A03)
    identity_string = ("manufacturer_string", "yjx-chip")
    usage = (0xFF01, 0x0010)
    interfaces = (2,)
    report_lengths = (65, 65, 0)

    def read_battery(self, device):
        request = bytes.fromhex("00 55 30 A5 2E 2E") + bytes(59)
        return _read_interrupt_battery(device, request, _decode_dragonfly_3_pro)


def _decode_ipi_qi_pro_online(reply):
    if (len(reply) == compx.PAYLOAD_LEN and reply.startswith(b"\x08\x03\x00")
            and reply[6] in (0, 1) and any(reply[3:-1])
            and reply[-1] == compx.checksum(reply[:-1])):
        return reply[6] == 1
    return None


def _decode_compx_power(reply):
    if (len(reply) != compx.PAYLOAD_LEN or not reply.startswith(b"\x08\x04\x00")
            or reply == bytes(compx.make_request())):
        return None
    sample = compx.parse_power(reply)
    if sample is None:
        return None
    level, _ = sample
    charging = reply[compx.POWER_INDEX]
    return level, charging == 1 if charging in (0, 1) else None


class IpiQiProProvider(_VerifiedReceiverProvider):
    # IPI 网页驱动把 FB4F 列为 2.4 GHz 鼠标，先查在线状态，再查电量。
    # https://controlhub.top/IPIGAME/cfg.json
    # https://controlhub.top/IPIGAME/
    name = "ipi_qi_pro"
    device_name = "IPI 奇 Pro"
    kind = "mouse"
    receiver = (0x3554, 0xFB4F)
    usage = compx.CONTROL_USAGE
    interfaces = (1,)
    report_lengths = (17, 17, None)
    report_proof = "ipi_qi_pro_report_verified"

    def read_battery(self, device):
        online = b"\x08\x03" + bytes(14)
        online += bytes((compx.checksum(online),))
        if _read_interrupt_battery(device, online, _decode_ipi_qi_pro_online) is not True:
            return None
        return _read_interrupt_battery(device, bytes(compx.make_request()), _decode_compx_power)


def _decode_dragonfly_3_se(reply):
    # 第九个载荷字节是电量，下一字节为 1 时是有线状态。
    if len(reply) == 64 and reply.startswith(b"\xAA\x30") and reply[9] != 1 and reply[8] <= 100:
        return reply[8], None
    return None


class VgnDragonfly3SeProvider(_VerifiedReceiverProvider):
    # VGN HUB 的 1A01 接收器使用永佳信 0x30 电量查询。
    # https://drive.vgnlab.com.cn/assets/index-zyg6Py1A.js
    name = "vgn_dragonfly_3_se"
    device_name = "VGN 蜻蜓 3 SE"
    kind = "mouse"
    receiver = (0x391D, 0x1A01)
    usage = (0xFF01, 0x0010)
    interfaces = (2,)
    report_lengths = (65, 65, None)
    report_proof = "dragonfly_3_se_report_verified"

    def read_battery(self, device):
        return _read_interrupt_battery(device, b"\x00\x55\x30" + bytes(62), _decode_dragonfly_3_se)


def _decode_apex5(reply):
    if (len(reply) != 32 or not reply.startswith(b"\x04\x5A\xA5\x01\x01\x00")
            or reply[6] not in (128, 129, 133, 134) or reply[7] not in (1, 2)):
        return None
    charging, tier = divmod(reply[12], 16)
    if charging == 1 and tier <= 6:
        return None, True
    if charging == 0 and tier <= 5:
        return tier * 20, False
    return None


class FlydigiApex5Provider(_VerifiedReceiverProvider):
    # GET_INFO 返回型号、连接方式和 0–5 档电量，读数为估算值。
    # https://github.com/mkaliaha/openflydigi/blob/main/flydigi/motion.py
    name = "flydigi_apex5"
    device_name = "飞智 APEX5"
    kind = "gamepad"
    receiver = (0x37D7, 0x2501)
    usage = (0xFFA0, 0x0001)
    interfaces = (2,)
    report_lengths = (32, 32, None)
    report_proof = "flydigi_apex5_report_verified"
    approximate = True

    def read_battery(self, device):
        request = bytes.fromhex("03 5A A5 01 02 03") + bytes(26)
        # 同一个集合也会产生异步报告，允许跳过更多帧。
        return _read_interrupt_battery(device, request, _decode_apex5, drain_reports=128, max_reports=128)


def _decode_delta_ii_level(reply):
    if (len(reply) == 64 and reply.startswith(b"\xCC\x12\x07")
            and reply[5:7] != b"\xFF\xAA" and 1 <= reply[6] <= 100):
        return reply[6]
    return None


def _decode_delta_ii_charging(reply):
    if len(reply) == 64 and reply.startswith(b"\xCC\x12\x08") and reply[5] in (0, 1):
        return reply[5] == 1
    return None


class _RogHeadsetProvider(_VerifiedReceiverProvider):
    kind = "headset"
    usage = (0xFF00, 0x0001)
    report_lengths = (64, 64, None)

    def read_battery(self, device):
        level = _read_interrupt_battery(device, b"\xCC\x12\x07" + bytes(61), self.decode_level)
        if level is None:
            return None
        try:
            charging = _read_interrupt_battery(device, b"\xCC\x12\x08" + bytes(61), self.decode_charging)
        except OSError:
            charging = None
        return level, charging


class RogFalchionWirelessProvider(_VerifiedReceiverProvider):
    # G-Helper 在 193E 的 MI_01 读取电量，魔导士系列的精确百分比位于第 11 字节。
    # https://github.com/seerge/g-helper/blob/main/app/Peripherals/Keyboard/Models/Falchion.cs
    name = "rog_falchion_wireless"
    device_name = "ROG 魔导士"
    kind = "keyboard"
    receiver = (0x0B05, 0x193E)
    interfaces = (1,)
    report_lengths = (65, 65, None)
    report_proof = "rog_falchion_wireless_report_verified"

    @staticmethod
    def read_battery(device):
        def decode(reply):
            if len(reply) == 64:
                reply = b"\0" + reply
            if len(reply) != 65 or not reply.startswith(b"\x00\x12\x01"):
                return None
            level, charging = reply[11], reply[9]
            if level > 100 or (level == 0 and charging != 1):
                return None
            return level, charging == 1 if charging in (0, 1) else None

        return _read_interrupt_battery(device, b"\x00\x12\x01".ljust(65, b"\0"), decode)


class RogDeltaIiProvider(_RogHeadsetProvider):
    # 2.4 GHz 接收器的查询走中断收发，电量和充电状态分别查询。
    # https://github.com/measureer/ROGDeltaTray/blob/main/docs/protocol.md
    name = "rog_delta_ii"
    device_name = "ROG Delta II"
    receiver = (0x0B05, 0x1AFA)
    interfaces = (3,)
    report_proof = "rog_delta_ii_report_verified"

    decode_level = staticmethod(_decode_delta_ii_level)
    decode_charging = staticmethod(_decode_delta_ii_charging)


def _decode_cetra_level(reply):
    if (len(reply) != 64 or not reply.startswith(b"\xCC\x12\x07")
            or reply[5:7] == b"\xFF\xAA"):
        return None
    earbuds = [level for level in reply[6:8] if 1 <= level <= 100]
    return min(earbuds) if earbuds else None


def _decode_cetra_charging(reply):
    if (len(reply) == 64 and reply.startswith(b"\xCC\x12\x08")
            and reply[5:7] != b"\xFF\xAA" and reply[5] != 0xFF):
        return bool(reply[5] & 0x03)
    return None


class RogCetraSpeedNovaProvider(_RogHeadsetProvider):
    # 左、右耳电量与耳机盒是独立字段，设备卡片使用有读数的耳机里的较低值。
    # https://github.com/seerge/g-helper/blob/main/app/Peripherals/Headset/Models/CetraSpeedNova.cs
    name = "rog_cetra_speednova"
    device_name = "ROG 降临 TWS SpeedNova"
    receiver = (0x0B05, 0x1AD3)
    report_proof = "rog_cetra_report_verified"
    decode_level = staticmethod(_decode_cetra_level)
    decode_charging = staticmethod(_decode_cetra_charging)


def _decode_xiaomi_mouse_4_pro(reply):
    if len(reply) == 32 and reply.startswith(b"\x00\x16\x02\x01") and 1 <= reply[4] <= 100:
        return reply[4], None
    return None


class XiaomiMouse4ProProvider(_VerifiedReceiverProvider):
    # 小米网页驱动 M001 的 0x16 电量命令，没有充电字段。
    # https://web.mieco.net/yuemi--manual/mouse/h/p/
    name = "xiaomi_mouse_4_pro"
    device_name = "小米鼠标 4 Pro"
    kind = "mouse"
    receiver = (0x2717, 0x50FC)
    usage = (0xFF03, 0)
    interfaces = (2,)
    report_lengths = (33, 33, None)
    report_proof = "xiaomi_mouse_4_pro_report_verified"

    def read_battery(self, device):
        return _read_interrupt_battery(device, b"\x00\x00\x16" + bytes(30), _decode_xiaomi_mouse_4_pro)


def _decode_xiaomi_gaming_mouse_2(reply):
    if (len(reply) != 64 or reply[0] != 5 or reply[2] not in (0, 1, 60)
            or reply[3] != 0x16 or not 1 <= reply[6] <= 100):
        return None
    charging = {1: False, 2: True}.get(reply[5])
    return reply[6], charging


class XiaomiGamingMouse2Provider(_VerifiedReceiverProvider):
    # 小米 M002 网页驱动的 2.4G 电量查询。Feature 5 的载荷首字节 1 选无线模式。
    # https://web.mieco.net/yuemi--manual/mouse/h/p/
    name = "xiaomi_gaming_mouse_2"
    device_name = "小米电竞鼠标 2"
    kind = "mouse"
    receiver = (0x2717, 0x5111)
    usage = (0xFFEF, 0)
    report_lengths = (None, None, 64)
    report_proof = "xiaomi_gaming_mouse_2_report_verified"

    def read_battery(self, device):
        request = b"\x05\x01\x16" + bytes(61)
        if device.send_feature_report(request) != len(request):
            return None
        time.sleep(0.1)
        return _decode_xiaomi_gaming_mouse_2(device.get_feature_report(5, 64))


class EweadnS9ProProvider(_VerifiedReceiverProvider):
    # 厂商驱动的电量页使用 Feature 03，报告可能出现在两个不同的厂商集合。
    # https://github.com/wushuai0802/myfinder-device-battery/issues/315
    name = "eweadn_s9_pro"
    device_name = "前行者 S9 Pro"
    kind = "mouse"
    receiver = (0x372E, 0x1026)
    report_lengths = (None, None, 64)
    report_proof = "eweadn_s9_pro_report_verified"

    def read_battery(self, device):
        request = bytes.fromhex("03 20 50 00 00 4F 81") + bytes(57)
        if device.send_feature_report(request) != len(request):
            return None
        time.sleep(0.1)
        reply = bytes(device.get_feature_report(3, len(request)))
        if len(reply) not in (16, 64) or reply[0] != 3 or reply[2] != 0:
            return None
        if len(reply) == 16:
            if reply[1] != 0x50 or reply[5] != 1:
                return None
        elif reply[4] != 0 or not 7 <= reply[3] <= 58:
            return None
        level, charging = reply[6] & 0x7F, bool(reply[6] & 0x80)
        return (level, charging) if level <= 100 and (level or charging) else None


class AtkN9V2UltraProvider(_VerifiedReceiverProvider):
    # ATK HUB 3.2.31 的 0x55 电量报告，保留设备实际声明的输入长度。
    # https://github.com/wushuai0802/myfinder-device-battery/issues/1127
    name = "atk_n9_v2_ultra"
    device_name = "ATK N9 V2 Ultra"
    kind = "headset"
    receiver = (0x373B, 0x12D6)
    usage = (0xFF90, 1)
    report_lengths = (None, 64, None)
    report_proof = "atk_n9_v2_ultra_report_verified"

    def read_battery(self, device):
        size = device.get_report_lengths()["input"]
        if not 22 <= size <= 64:
            return None

        def decode(reply):
            if (len(reply) == size and reply.startswith(b"\x55\x65")
                    and reply[2] <= 100 and reply[3] in (2, 3, 4)):
                return reply[2], reply[3] == 3
            return None

        return _read_interrupt_battery(device, b"\x55\x65\x01" + bytes(61), decode)


# 每 10% 一个电压标定点，充电和放电分开换算。
# https://github.com/davidsantanaalves/HyperBatteryMonitor/blob/999d40bc1502d6e932c5c3df4e6a32d5f00c7158/Devices/CloudStingerCoreWirelessDevice.cs
_STINGER_DISCHARGE_MV = (3517.4, 3650.8, 3699.8, 3738.1, 3763.3, 3784.7, 3838.1, 3905.2, 3954.2, 4042.3, 4120.5)
_STINGER_CHARGE_MV = (3400, 3830.9, 3870.7, 3916.2, 3929.9, 3945.6, 3967.4, 4000, 4049.7, 4090, 4130)
_STINGER_CONNECTION = bytes.fromhex("FF 07 00 FD 04 00 00 02 82 03 05 29 0F 00 00 03 68 10 00 00")
_STINGER_BATTERY = bytes.fromhex("FF 07 00 FD 04 0C F1 02 01 04 F0 0C")


def _decode_stinger_connection(reply):
    if (reply[0] != 0xFF or reply[1:3] in (b"\x01\x00", b"\x12\x05")
            or not any(reply[1:]) or reply.startswith(_STINGER_CONNECTION)):
        return None
    return reply[11] == 1 if reply[11] in (0, 1) else None


def _decode_stinger_battery(reply):
    if not reply.startswith(b"\xFF\x12\x05"):
        return None
    state = reply[9]
    if state == 6:
        return 100, False
    mv = int.from_bytes(reply[11:13], "little")
    if state not in (3, 5) or not 2500 <= mv <= 5000:
        return None
    charging = state == 5
    curve = _STINGER_CHARGE_MV if charging else _STINGER_DISCHARGE_MV
    if mv <= curve[0]:
        return 0, charging
    for tier, (low, high) in enumerate(zip(curve, curve[1:])):
        if mv <= high:
            return int(10 * (tier + (mv - low) / (high - low))), charging
    return 100, charging


class HyperXStingerCoreProvider(_VerifiedReceiverProvider):
    name = "hyperx_stinger_core"
    device_name = "HyperX Cloud Stinger Core Wireless"
    kind = "headset"
    receiver = (0x03F0, 0x0A93)
    usage = (0xFF00, 1)
    report_lengths = (None, None, None)
    report_proof = "hyperx_stinger_core_report_verified"
    approximate = True

    def read_battery(self, device):
        size = device.get_report_lengths()["feature"]
        if not 32 <= size <= 128:
            return None
        if self._query(device, size, _STINGER_CONNECTION, _decode_stinger_connection) is not True:
            return None
        return self._query(device, size, _STINGER_BATTERY, _decode_stinger_battery)

    @staticmethod
    def _query(device, size, command, decode):
        if device.send_feature_report(command.ljust(size, b"\0")) != size:
            return None
        for _ in range(10):
            time.sleep(0.02)
            reply = bytes(device.get_feature_report(0xFF, size))
            if len(reply) == size and (value := decode(reply)) is not None:
                return value
        return None


class AtkNanoMProvider(_VerifiedReceiverProvider):
    # ATK HUB 将 12E9 标为 Nano-M，与其他接收器型号分开识别。
    # https://github.com/papelblume/atk-tool-plus/blob/main/registry.go
    name = "atk_nano_m"
    device_name = "ATK 8K Nano-M"
    kind = "mouse"
    receiver = (0x373B, 0x12E9)
    report_lengths = (17, 17, None)
    report_proof = "atk_nano_m_report_verified"

    def read_battery(self, device):
        return _read_interrupt_battery(device, bytes(compx.make_request()), _decode_compx_power)


class VgnS99Provider(_VerifiedReceiverProvider):
    # VGN HUB 的 0x1A 电量查询。5088 被多款键盘共用，以产品字符串限定原装 S99。
    # https://drive.vgnlab.com.cn/assets/index-zyg6Py1A.js
    name = "vgn_s99"
    device_name = "VGN S99"
    kind = "keyboard"
    receiver = (0x320F, 0x5088)
    identity_string = ("product_string", "vgn s99 2.4g dongle")
    usage = (0xFF1C, 0x0092)
    report_lengths = (64, 64, None)
    report_proof = "vgn_s99_report_verified"

    def read_battery(self, device):
        def decode(reply):
            if (len(reply) == 64 and reply.startswith(b"\x04\x00\x00\x1A\x06")
                    and 1 <= reply[8] <= 100):
                return reply[8], None
            return None

        return _read_interrupt_battery(device, b"\x04\x00\x00\x1A\x06" + bytes(59), decode)


class MchoseK7UltraProvider(_VerifiedReceiverProvider):
    # K7 Ultra 的短报告实测；同名 V2 不使用此接收器协议。
    # https://github.com/duyban23/mchose-battery
    name = "mchose_k7_ultra"
    device_name = "迈从 K7 Ultra"
    kind = "mouse"
    receiver = (0x3837, 0x1001)
    usage = (0xFF01, 1)
    identity_string = ("product_string", "mchose k7 ultra")
    report_lengths = (None, None, None)
    report_proof = "mchose_k7_ultra_report_verified"

    def read_battery(self, device):
        size = device.get_report_lengths()["feature"]
        if size not in (21, 65):
            return None
        request = mchose.make_request(mchose.CMD_STATUS, mchose.SHORT_REPORT, mchose.SHORT_LEN)
        request = request.ljust(size, b"\0")
        previous = None
        for _ in range(6):
            if device.send_feature_report(request) != size:
                return None
            time.sleep(mchose.ATTEMPT_GAP)
            reply = bytes(device.get_feature_report(mchose.SHORT_REPORT, size))
            if not (len(reply) in (21, 65) and reply.startswith(b"\x11\xF9\xC8\xC7")):
                previous = None
                continue
            reading = mchose.parse_status(reply)
            if reading is None or reading[2] == 0:
                previous = None
                continue
            signature = reply[2:13]
            if signature == previous:
                level, charge, _, _ = reading
                return level, charge == 1 if charge in (0, 1) else None
            previous = signature
        return None


class _PassiveBatteryProvider(Provider):
    def __init__(self, _receiver):
        self._reader = self._path = self._reading = None

    def close(self):
        reader = self._reader
        self._reader = self._path = self._reading = None
        if reader is not None:
            reader.close()

    def poll(self):
        paths = [row["path"] for row in hid.enumerate(*self.target)
                 if row.get(self.report_proof) is True]
        if len(paths) != 1:
            self.close()
            return []
        if self._path != paths[0]:
            self.close()
            self._reader = hid.device()
            try:
                self._reader.open_path(paths[0], read_only=True)
                self._size = self._reader.get_report_lengths()["input"]
                if self._size not in self.input_lengths:
                    self.close()
                    return []
                self._reader.set_nonblocking(True)
                self._path = paths[0]
            except OSError:
                self.close()
                return []

        try:
            for _ in range(64):
                reply = bytes(self._reader.read(self._size, 0))
                if not reply:
                    break
                level = self.decode(reply)
                if level is not None:
                    self._reading = level, time.monotonic()
        except OSError:
            self.close()
            return []
        if self._reading is None:
            return []
        level, observed = self._reading
        return [DeviceStatus(self.name, self.device_name, level, source=self.name,
                             kind=self.kind, charging_known=False, ui_params={"daozai_observed": observed})]


class InphicIn9NearlinkProvider(_PassiveBatteryProvider):
    # 642C 实机每约 30 秒推送一次，保持只读句柄以便 Windows 缓存报告。
    # https://github.com/wushuai0802/myfinder-device-battery/issues/959
    name = "inphic_in9_nearlink"
    device_name = "英菲克 IN9 星闪版"
    kind = "mouse"
    target = (0x7768, 0x642C)
    report_proof = "inphic_in9_report_verified"
    input_lengths = (64,)

    @staticmethod
    def decode(reply):
        # 链路切换会推送临时 0%；第八字节的充电语义尚未确认。
        if len(reply) == 64 and reply.startswith(b"\x06\xFA\x03\x00\x00\x03") and 1 <= reply[6] <= 100:
            return reply[6]
        return None


class AjazzAk820MaxPlusProvider(_PassiveBatteryProvider):
    # 唤醒时主动上报。电量字节为 0x4E 时原厂界面显示约 80%。
    # https://github.com/Renly1994/xiaotang-daozai/issues/267#issuecomment-7278965135
    name = "ajazz_ak820_max_plus"
    device_name = "黑爵 AK820 MAX PLUS"
    kind = "keyboard"
    target = (0x1A2C, 0x8FFF)
    report_proof = "ajazz_ak820_max_plus_report_verified"
    input_lengths = (8, 9)

    @staticmethod
    def decode(reply):
        if len(reply) == 8 and reply.startswith(b"\xAA\x55\xCC\x33\x0E") and 1 <= reply[5] <= 100:
            return reply[5]
        return None


class AulaF87ProV2DProvider(_VerifiedReceiverProvider):
    # 狼蛛原机 USB 抓包确认状态页 00 以及电量字段的位置。
    # https://github.com/wushuai0802/myfinder-device-battery/blob/main/engine/providers/aula_keyboard.py
    name = "aula_f87_pro_v2d"
    device_name = "狼蛛 F87 Pro V2D"
    kind = "keyboard"
    receiver = 0x0C45, 0xFEFE
    usage = 0xFF60, 0x0061
    interfaces = (3,)
    identity_string = "product_string", "aula f87prov2d dongle"
    report_lengths = 33, 33, None
    report_proof = "aula_f87_pro_v2d_report_verified"

    def read_battery(self, device):
        return _read_interrupt_battery(device, b"\x00\xAA\x10\x18".ljust(33, b"\0"), self.decode)

    @staticmethod
    def decode(reply):
        if len(reply) == 32 and reply.startswith(b"\x55\x10\x18\x00") and 1 <= reply[25] <= 100:
            return reply[25], None
        return None


class NuphyWh80Provider(_VerifiedReceiverProvider):
    # FerrisPulse 的 WH80 路径先读当前配置，再从该配置的偏移读取电量。
    # https://github.com/Ferris-echo/FerrisPulse/blob/main/src/Hardware/NuphyDeviceHelper.cs
    # 接收器 V105 固件的接口 1 为 0001:0000，无编号的 64 字节载荷。
    # https://github.com/LOVECHEN/nuphy-firmware/releases/tag/official-wh80-dongle
    name = "nuphy_wh80"
    device_name = "NuPhy WH80"
    kind = "keyboard"
    receiver = 0x19F5, 0x8F01
    usage = 0x0001, 0x0000
    interfaces = (1,)
    report_lengths = 65, 65, None
    report_proof = "nuphy_wh80_verified"

    @staticmethod
    def read_battery(device):
        def read_value(command, offset, size):
            low, high = offset & 0xFF, offset >> 8
            request = bytes((0, 0x55, command, 0, (size + low + high) & 0xFF,
                             size, low, high, 0)).ljust(65, b"\0")

            def decode(reply):
                if len(reply) == 65 and reply[0] == 0:
                    reply = reply[1:]
                if (len(reply) == 64 and reply[0] in (0xAA, 0x55)
                        and reply[1] == command and reply != request[1:]):
                    return reply[8]
                return None

            return _read_interrupt_battery(device, request, decode)

        mode = read_value(0x04, 0, 16)
        if mode is None or not 0 <= mode <= 3:
            return None
        value = read_value(0x05, mode * 64 + 32, 1)
        if value is None or (value & 0x7F) > 100:
            return None
        return value & 0x7F, None


class MchoseK7V2UltraPlusProvider(_VerifiedReceiverProvider):
    # 岛仔 #267 实测 1014 的 0x0900 协议和既有 1018 路线相同。
    # https://github.com/Renly1994/xiaotang-daozai/issues/267#issuecomment-7238521196
    name = "mchose_k7_v2_ultra_plus"
    device_name = "迈从 K7 V2 Ultra+"
    kind = "keyboard"
    receiver = 0x3837, 0x1014
    usage = 0xFF01, 1
    interfaces = (2,)
    report_lengths = 64, 64, None
    report_proof = "mchose_k7_1014_verified"

    def matches(self, row):
        # 1014 也有 A7 V3 Ultra+ 的反馈，避免在鼠标上运行键盘定时查询。
        product = (row.get("product_string") or "").strip().casefold()
        return not product.startswith("mchose a7 ") and super().matches(row)

    @staticmethod
    def read_battery(device):
        return _read_interrupt_battery(device, mchose.make_mc_request(), mchose.parse_mc_info)


def _decode_mchose_1015_keyboard(reply):
    payload = mchose.mc_payload(reply)
    if (payload is None or len(payload) < 20 or payload[:4] != b"\x37\x38\x23\x20"
            or payload[10] == 0):
        return None
    return mchose.parse_mc_info(reply)


class Mchose1015KeyboardProvider(_VerifiedReceiverProvider):
    # K87 V3 的 0900 键盘状态页已有实机记录，同系列两个型号使用同一查询。
    # https://github.com/ferloom/Wireless-Device-Battery-Monitor/blob/main/src/drivers/mchose_modern.rs
    # https://github.com/BochengYao/MCHOSE-Keyboard-Battery/blob/main/docs/compatibility.md
    name = "mchose_1015_keyboard"
    kind = "keyboard"
    receiver = target = (0x3837, 0x1015)
    usage = (0xFF80, 1)
    report_lengths = (64, 64, None)
    report_proof = "mchose_1015_keyboard_report_verified"
    models = {
        "mchose k87 v3 2.4g": "迈从 K87 V3",
        "mchose g98 v3 2.4g": "迈从 G98 V3",
        "mchose g87 v3 2.4g": "迈从 G87 V3",
    }

    def matches(self, row):
        product = (row.get("product_string") or "").strip().casefold()
        return product in self.models and super().matches(row)

    def read_selected_collection(self, device, row):
        self.device_name = self.models[row["product_string"].strip().casefold()]
        return _read_interrupt_battery(device, mchose.make_mc_request(), _decode_mchose_1015_keyboard)


class _SonixKeyboardStatusProvider(_VerifiedReceiverProvider):
    kind = "keyboard"
    usage = 0xFF60, 0x0061
    report_lengths = 33, 33, None
    report_proof = "sonix_keyboard_status_verified"

    @staticmethod
    def read_battery(device):
        def decode(reply):
            if len(reply) == 33 and reply[0] == 0:
                reply = reply[1:]
            if len(reply) == 32:
                level = attackshark_x66.parse_reply(reply)
                if level is not None:
                    return level, None
            return None

        return _read_interrupt_battery(device, bytes(attackshark_x66.make_request()), decode, timeout=0.5)


class AjazzAk980V2Provider(_SonixKeyboardStatusProvider):
    # AK980 V2 的实测回包为 20 01 00 64；FEFE 由多款键盘共用，先核对产品名。
    # https://github.com/YellowHearth1/ajazz-ak980-v2-linux/blob/main/docs/PROTOCOL.md
    name = "ajazz_ak980_v2"
    device_name = "黑爵 AK980"
    receiver = 0x0C45, 0xFEFE
    interfaces = (3,)

    def matches(self, row):
        if not super().matches(row):
            return False
        product = (row.get("product_string") or "").casefold().split()
        if product[:1] in (["ajazz"], ["黑爵"]):
            product = product[1:]
        return product[:1] in (["ak980"], ["ak980v2"])


class GanssGs3104tProProvider(_SonixKeyboardStatusProvider):
    # 采用 #267 的无线产品串与 FF60:0061，按 GANSS 同系列公开读法查询电量。
    # https://github.com/Ferris-echo/FerrisPulse/blob/main/src/Hardware/GanssDeviceHelper.cs
    name = "ganss_gs3104t_pro"
    device_name = "GANSS GS3104T Pro"
    receiver = 0x05AC, 0x024F
    identity_string = "product_string", "gs3104t-pro 2.4g"


class VgnDragonfly3TurboPlusProvider(_VerifiedReceiverProvider):
    # V HUB 的 KC2 设备表与实测 #856 使用相同的 B3/B4 状态报告。
    # https://github.com/wushuai0802/myfinder-device-battery/issues/856
    name = "vgn_dragonfly3_turbo_plus"
    device_name = "VGN 蜻蜓 3 Turbo+"
    kind = "mouse"
    receiver = 0x391D, 0x1A21
    usage = 0xFFC1, 1
    interfaces = (1,)
    report_lengths = 64, 64, None
    report_proof = "vgn_turbo_plus_kc2_verified"

    @staticmethod
    def read_battery(device):
        def decode(reply):
            if len(reply) == 64 and reply[:2] == b"\xB4\x06" and 0 < (reply[20] & 0x7F) <= 100:
                return reply[20] & 0x7F, None
            return None

        return _read_interrupt_battery(device, b"\xB3\x06".ljust(64, b"\0"), decode)


class VgnF1V5TurboPlusProvider(VgnDragonfly3TurboPlusProvider):
    name = "vgn_f1_v5_turbo_plus"
    device_name = "VGN 蜻蜓 F1 V5 Turbo+"
    receiver = 0x391D, 0x1A23


class VgnF2TurboPlusProvider(_VerifiedReceiverProvider):
    # V HUB 的 Y2 通道先查询 03 在线标记，再读 04 电量。两条指令均不修改设备设置。
    # https://drive.vgnlab.com.cn/assets/index-zyg6Py1A.js
    name = "vgn_f2_turbo_plus"
    device_name = "VGN 蜻蜓 F2 Turbo+"
    kind = "mouse"
    receiver = 0x391D, 0x1A31
    usage = 0xFF02, 2
    interfaces = (1,)
    report_lengths = 17, 17, None
    report_proof = "vgn_f2_turbo_plus_verified"

    @staticmethod
    def read_battery(device):
        def status(command):
            body = bytes((8, command)).ljust(16, b"\0")
            request = body + bytes((0x55 - sum(body),))

            def decode(reply):
                if len(reply) == 17 and reply[:4] == bytes((8, command, 0, 0)) and reply != request:
                    return reply[6], reply[7]
                return None

            return _read_interrupt_battery(device, request, decode)

        online = status(3)
        if online is None or online[0] != 1:
            return None
        battery = status(4)
        if battery is None or battery[0] > 100:
            return None
        return battery[0], {0: False, 1: True}.get(battery[1])


class _VgnBytechKeyboardProvider(_VerifiedReceiverProvider):
    kind = "keyboard"
    usage = 0xFF60, 0x0061
    report_lengths = 64, 64, None
    report_charging = True
    drain_reports = 4

    def matches(self, row):
        return super().matches(row) and bool(row.get(self.report_id_key))

    def read_selected_collection(self, device, row):
        report_id = row[self.report_id_key]
        request = bytes((report_id, 0x87, 0, 0, 1)).ljust(63, b"\0")
        request += bytes(((255 - sum(request)) & 0xFF,))

        def decode(reply):
            if (len(reply) == 64 and reply[:3] == request[:3] and reply[4:6] == b"\x01\x00"
                    and 2 <= reply[6] <= 56 and 1 <= reply[7] <= 100):
                return reply[7], bool(reply[8] & 0xF0) if self.report_charging else None
            return None

        return _read_interrupt_battery(device, request, decode, drain_reports=self.drain_reports, timeout=1.0)


class VgnV87ProV2Provider(_VgnBytechKeyboardProvider):
    # VGN HUB 把 2A06 路由到 Bytech V3 的 getBatteryStatus，报告号取自 HID 描述符。
    # https://drive.vgnlab.com.cn/assets/vendor-bytech-BFFWoupK.js
    name = "vgn_v87_pro_v2"
    device_name = "VGN V87 Pro V2"
    receiver = 0x391D, 0x2A06
    interfaces = (3,)
    identity_string = "product_string", "vgn v87pro v2 2.4g dongle"
    report_id_key = "vgn_v87_pro_v2_report_id"


class VgnV98ProV4Provider(_VgnBytechKeyboardProvider):
    # 2A03 已有实测直连回包。2A04 和 TIMI 沿用驱动中的同一只读指令。
    # https://github.com/wushuai0802/myfinder-device-battery/pull/1333
    name = "vgn_v98_pro_v4"
    device_name = "VGN V98 Pro V4"
    receiver = 0x391D, 0x2A03
    report_id_key = "vgn_v98_pro_v4_report_id"
    report_charging = False
    drain_reports = 64


class VgnV98ProV4AlternateProvider(VgnV98ProV4Provider):
    name = "vgn_v98_pro_v4_alt"
    receiver = 0x391D, 0x2A04


class VgnV98ProV4TimiProvider(VgnV98ProV4Provider):
    name = "vgn_v98_pro_v4_timi"
    device_name = "VGN V98 Pro V4 TIMI"
    receiver = 0x391D, 0x2A0A


class _HuafendaDeviceInfoProvider(_VerifiedReceiverProvider):
    kind = "keyboard"
    usage = 0xFF60, 0x0061
    report_lengths = None, None, None
    report_proof = "huafenda_device_info_verified"
    confirmed_identity = True

    def matches(self, row):
        product = (row.get("product_string") or "").strip().casefold()
        return super().matches(row) and product in self.product_strings

    def read_selected_collection(self, device, row):
        caps = device.get_report_lengths()
        size = caps["output"]
        if size not in (33, 65) or caps["input"] != size:
            return None
        chunk = min(self.info_size, size - 9)
        # 型号和电量都在第一个分包，只需读取地址 0。
        request = bytes((0, 0xAA, 0x10, chunk, 0, 0, 0, int(chunk == self.info_size))).ljust(size, b"\0")

        def decode(reply):
            if len(reply) == size and reply[0] == 0:
                reply = reply[1:]
            if (len(reply) != size - 1 or reply[:2] != b"\x55\x10"
                    or not 19 <= reply[2] <= chunk or reply[3:5] != b"\0\0"):
                return None
            return self.device_info(reply[8:], row)

        return _read_interrupt_battery(device, request, decode, timeout=0.5)


class EweadnX87V2Provider(_HuafendaDeviceInfoProvider):
    # E HUB 3.0 的 2.4G 设备信息。FEF9 还被 X87 Neon 等型号使用。
    # https://www.eweadn.com/driveDownload
    name = "eweadn_x87_v2"
    device_name = "前行者 X87 V2"
    receiver = 0x0C45, 0xFEF9
    product_strings = ("2.4g dongle", "x87 v2")
    info_size = 56

    def is_model(self, info, row):
        if info[12:16] == b"\x03\x00\x0a\x00":
            return False
        product = (row.get("product_string") or "").strip().casefold()
        return product == "x87 v2" or info[4:8] == b"\x45\x0c\xbb\x80"

    def device_info(self, info, row):
        if info[16] != 2 or not self.is_model(info, row):
            return None
        level = info[17]
        charging = {0: False, 1: True, 2: True}.get(info[18])
        if level > 100 or (level == 0 and charging is not True):
            return None, None
        return level, charging


class EweadnX87V2OneKProvider(EweadnX87V2Provider):
    name = "eweadn_x87_v2_1k"
    device_name = "前行者 X87 V2 (1K)"
    receiver = 0x0C45, 0xFEFA
    product_strings = ("eweadn x87",)

    def is_model(self, info, _row):
        return info[14:16] == b"\x7e\x00" or info[4:8] == b"\x45\x0c\xb3\x80"


class ZornherZh980Provider(_HuafendaDeviceInfoProvider):
    # 佐赫驱动按厂商 10 和产品 2 匹配 ZH980。有线版也使用同一 VID/PID。
    # https://zuohe.driveall.cn/
    name = "zornher_zh980"
    device_name = "佐赫 ZH980"
    receiver = 0x05AC, 0x024F
    product_strings = ("2.4g dongle",)
    info_size = 48

    @staticmethod
    def device_info(info, _row):
        if info[12:16] == b"\x0a\x00\x02\x00":
            return None, None
        return None


class HecateG4mProProvider(_VerifiedReceiverProvider):
    # HECATE Connect 的电量寄存器读取（0x47E6C0，寄存器 06）。
    # https://cn-oss.edifier.com/Uploads/images/2024/01/15/2024011509165217052814126141.zip
    name = "hecate_g4m_pro"
    device_name = "漫步者 HECATE G4M PRO"
    kind = "mouse"
    receiver = 0x320F, 0x7063
    usage = 0xFF1C, 0x0092
    identity_string = "product_string", "hecate g4m pro"
    report_lengths = 64, 64, None
    report_proof = "hecate_g4m_pro_report_verified"

    def read_battery(self, device):
        request = b"\x04\x20\x00\x1A\x06".ljust(64, b"\0")
        return _read_interrupt_battery(device, request, self.decode, timeout=1.4)

    @staticmethod
    def decode(reply):
        if (len(reply) == 64 and reply[0] == 4 and reply[3] == 0x1A
                and reply[7] not in (0xFE, 0xFF) and 1 <= reply[8] <= 100):
            return reply[8], None
        return None


class DareuEk87ProProvider(_VerifiedReceiverProvider):
    # 官方网页驱动的实机抓包，电量寄存器在键盘休眠时仍可能保留旧值。
    # https://github.com/Renly1994/xiaotang-daozai/issues/267#issuecomment-7181199203
    name = "dareu_ek87_pro"
    device_name = "达尔优 EK87 Pro"
    kind = "keyboard"
    receiver = (0x260D, 0x0037)
    identity_string = ("product_string", "usb 2.4g receiver")
    usage = (0x000C, 0x0001)
    interfaces = (3,)
    report_lengths = (0, 0, 65)

    def read_battery(self, device):
        request = bytes.fromhex("00 10 03 07 80") + bytes(60)
        for _ in range(3):
            if device.send_feature_report(request) != len(request):
                return None
            reply = bytes(device.get_feature_report(0, len(request)))
            if (len(reply) == 65 and reply.startswith(b"\x00\x12\x03\x07\x80\x00\x00")
                    and reply[8] <= 100 and reply[9] == 100):
                # 实机已确认标志 0 表示未充电，其他标志保留未知。
                return reply[8], False if reply[7] == 0 else None
        return None
