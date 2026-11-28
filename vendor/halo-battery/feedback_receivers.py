"""读取有明确 HID 接口及电量协议的 USB 无线设备。"""

import time

import hid

from providers import compx
from providers.base import DeviceStatus, Provider


class _VerifiedReceiverProvider(Provider):
    interfaces = None
    identity_string = None
    report_proof = None
    approximate = False

    def matches(self, row):
        if ((row.get("vendor_id"), row.get("product_id")) != self.receiver
                or (row.get("usage_page"), row.get("usage")) != self.usage
                or (self.interfaces is not None and row.get("interface_number") not in self.interfaces)
                or (self.report_proof is not None and row.get(self.report_proof) is not True)):
            return False
        if self.identity_string is not None:
            key, expected = self.identity_string
            return (row.get(key) or "").strip().casefold() == expected
        return True

    def poll(self):
        paths = [row["path"] for row in hid.enumerate(*self.receiver) if self.matches(row)]
        if len(paths) != 1:
            return []

        device = hid.device()
        try:
            device.open_path(paths[0])
            caps = device.get_report_lengths()
            lengths = zip(("input", "output", "feature"), self.report_lengths)
            if any(expected is not None and caps[key] != expected for key, expected in lengths):
                return []
            sample = self.read_battery(device)
        except OSError:
            return []
        finally:
            device.close()

        if sample is None:
            return []
        level, charging = sample
        return [DeviceStatus(self.name, self.device_name, level=level, charging=charging is True,
                             source=self.name, kind=self.kind, charging_known=charging is not None,
                             approx=f"about {level}%" if self.approximate and level is not None else "")]


def _read_interrupt_battery(device, request, decode, *, drain_reports=4, max_reports=8):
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
    deadline = time.monotonic() + 0.30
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


def _decode_ipi_qi_pro_power(reply):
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
        return _read_interrupt_battery(device, bytes(compx.make_request()), _decode_ipi_qi_pro_power)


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


class RogDeltaIiProvider(_VerifiedReceiverProvider):
    # 2.4 GHz 接收器的查询走中断收发，电量和充电状态分别查询。
    # https://github.com/measureer/ROGDeltaTray/blob/main/docs/protocol.md
    name = "rog_delta_ii"
    device_name = "ROG Delta II"
    kind = "headset"
    receiver = (0x0B05, 0x1AFA)
    usage = (0xFF00, 0x0001)
    interfaces = (3,)
    report_lengths = (64, 64, None)
    report_proof = "rog_delta_ii_report_verified"

    def read_battery(self, device):
        level = _read_interrupt_battery(device, b"\xCC\x12\x07" + bytes(61), _decode_delta_ii_level)
        if level is None:
            return None
        try:
            charging = _read_interrupt_battery(device, b"\xCC\x12\x08" + bytes(61), _decode_delta_ii_charging)
        except OSError:
            charging = None
        return level, charging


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
