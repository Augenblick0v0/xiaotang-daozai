"""实机报告的电量回放及相邻接收器拒绝测试。"""

from collections import deque
import sys
from types import ModuleType, SimpleNamespace
import unittest
from unittest.mock import patch

from worker import Engine, Gateway, Receiver, ScopedProvider
with patch.dict(sys.modules, {"hid": ModuleType("hid")}):
    import feedback_receivers as readers
    from providers import lamzu, rapoo


L8 = readers.MachenikeL8MaxProvider
DRAGONFLY = readers.VgnDragonfly3ProProvider
EK87 = readers.DareuEk87ProProvider


def report(hex_prefix, size):
    return bytes.fromhex(hex_prefix).ljust(size, b"\0")


def row(provider, path=b"control", **changes):
    metadata = {
        "path": path, "vendor_id": provider.receiver[0], "product_id": provider.receiver[1],
        "interface_number": provider.interfaces[0] if provider.interfaces else 1,
        "usage_page": (provider.usage or (0xFF00, 1))[0], "usage": (provider.usage or (0xFF00, 1))[1],
    }
    if identity := provider.identity_string:
        metadata[identity[0]] = identity[1].upper()
    if proof := getattr(provider, "report_proof", None):
        metadata[proof] = True
    return {**metadata, **changes}


class FakeDevice:
    def __init__(self, caps, replies=(), pending=()):
        self.caps = dict(zip(("input", "output", "feature"), caps))
        self.replies = deque(replies)
        self.pending = deque(pending)
        self.opened = []
        self.writes = []
        self.reads = []
        self.closed = 0
        self.nonblocking = False

    def open_path(self, path):
        self.opened.append(path)

    def close(self):
        self.closed += 1

    def get_report_lengths(self):
        return self.caps

    def set_nonblocking(self, enabled):
        self.nonblocking = enabled

    def write(self, data):
        self.writes.append(("output", bytes(data)))
        return len(data)

    def send_feature_report(self, data):
        self.writes.append(("feature", bytes(data)))
        return len(data)

    def read(self, size, timeout_ms):
        self.reads.append(("interrupt", size, timeout_ms))
        if self.nonblocking:
            return self.pending.popleft() if self.pending else b""
        return self.replies.popleft() if self.replies else b""

    def get_feature_report(self, report_id, size):
        self.reads.append(("feature", report_id, size))
        return self.replies.popleft() if self.replies else b""


class FeedbackReceiversTests(unittest.TestCase):
    def test_falchion_reads_percent_instead_of_ten_step_gauge(self):
        provider = readers.RogFalchionWirelessProvider
        request = report("00 12 01", 65)
        reply = report("00 12 01 00 00 00 08 00 00 01 00 4E", 65)
        selected = row(provider, usage_page=0xFF00)
        device = FakeDevice((65, 65, 0), replies=[request[1:], reply[1:]])
        status, = self.poll(provider, device, selected)
        self.assertEqual((status.level, status.charging), (78, True))
        self.assertEqual(device.writes, [("output", request)])
        self.assertEqual(self.poll(provider, device, {**selected, "interface_number": 0}), [])

    def test_rapoo_vt9_mini_only_listens_on_verified_vendor_collection(self):
        provider = rapoo.RapooProvider()
        record = {
            "vendor_id": 0x24AE, "product_id": 0x1861, "path": b"receiver",
            "interface_number": 1, "usage_page": 0xFF00, "usage": 0x0E,
        }
        device = FakeDevice((32, 0, 0), replies=[report("BB B0 42 20 03 01 4E", 32)])
        with patch.object(rapoo.hidlist, "enumerate", return_value=[record]), \
             patch.object(rapoo, "hid", SimpleNamespace(device=lambda: device)), \
             patch.object(device, "open_path") as opened:
            self.assertEqual(provider.poll(), [])
            opened.assert_not_called()
            record["rapoo_vt9_mini_report_verified"] = True
            status, = provider.poll()
            self.assertEqual((status.name, status.level), ("雷柏 VT9 Pro Mini", 78))
            opened.assert_called_once_with(b"receiver", read_only=True)
            self.assertEqual(device.writes, [])

    def test_lamzu_shared_receiver_does_not_guess_paired_mouse(self):
        provider = lamzu.LamzuAtlantisProvider()
        for product, name in (
            ("LAMZU 8K Dongle", "LAMZU 共用 2.4G 接收器"),
            ("LAMZU Thorn", "LAMZU Thorn"),
        ):
            with self.subTest(product=product):
                record = {"product_id": 0xF510, "product_string": product, "path": b"receiver"}
                with patch.object(lamzu.hidlist, "enumerate", return_value=[record]), \
                     patch.object(lamzu, "compx_output_length", return_value=lamzu.COMPX_PAYLOAD_LEN), \
                     patch.object(provider, "_query_compx", return_value=([], (78, False))):
                    status, = provider.poll()
                    self.assertEqual((status.name, status.level), (name, 78))

    def poll(self, provider, device, *rows):
        hid = SimpleNamespace(enumerate=lambda *_: rows, device=lambda: device)
        with patch.object(readers, "hid", hid):
            return provider().poll()

    def test_x87_v2_shared_receiver_uses_inner_model_and_wireless_mode(self):
        provider = readers.EweadnX87V2Provider
        selected = row(provider, product_string="2.4G Dongle")
        request = report("00 AA 10 18", 33)
        reply = report("55 10 18 00 00 00 00 00 00 00 00 00 45 0C BB 80 "
                       "00 00 00 00 00 00 00 00 02 4E 01", 32)
        device = FakeDevice((33, 33, 0), [request[1:], reply])
        status, = self.poll(provider, device, selected)
        self.assertEqual((status.name, status.level, status.charging), ("前行者 X87 V2", 78, True))
        self.assertEqual(device.writes, [("output", request)])

        for changed in (reply[:14] + b"\x06" + reply[15:], reply[:24] + b"\0" + reply[25:],
                        reply[:20] + b"\x03\0\x0a\0" + reply[24:],
                        reply[:3] + b"\x18" + reply[4:]):
            self.assertEqual(self.poll(provider, FakeDevice((33, 33, 0), [changed]), selected), [])

        asleep = reply[:25] + b"\0\0" + reply[27:]
        status, = self.poll(provider, FakeDevice((33, 33, 0), [asleep]), selected)
        self.assertIsNone(status.level)
        self.assertFalse(status.charging_known)
        self.assertTrue(status.ui_params["daozai_identity_confirmed"])

    def test_x87_v2_1k_accepts_the_official_product_on_65_byte_reports(self):
        provider = readers.EweadnX87V2OneKProvider
        request = report("00 AA 10 38 00 00 00 01", 65)
        reply = report("00 55 10 38 00 00 00 00 00 00 00 00 00 45 0C FA FE "
                       "00 00 00 00 00 00 7E 00 02 5A 00", 65)
        selected = row(provider, product_string="EWEADN X87")
        device = FakeDevice((65, 65, 0), [reply])
        status, = self.poll(provider, device, selected)
        self.assertEqual((status.name, status.level, status.charging), ("前行者 X87 V2 (1K)", 90, False))
        self.assertEqual(device.writes, [("output", request)])
        different = FakeDevice((65, 65, 0), [reply])
        self.assertEqual(self.poll(provider, different, {**selected, "product_string": "2.4G Dongle"}), [])
        self.assertEqual(different.opened, [])

    def test_zh980_reports_identity_only_after_official_model_pair(self):
        provider = readers.ZornherZh980Provider
        selected = row(provider, product_string="2.4G Dongle")
        reply = report("55 10 30 00 00 00 00 00 00 00 00 00 AC 05 4F 02 "
                       "00 00 00 00 0A 00 02 00 02 54 01", 64)
        device = FakeDevice((65, 65, 0), [reply])
        status, = self.poll(provider, device, selected)
        self.assertEqual((status.name, status.level, status.charging_known), ("佐赫 ZH980", None, False))
        self.assertTrue(status.ui_params["daozai_identity_confirmed"])
        self.assertEqual(device.writes, [("output", report("00 AA 10 30 00 00 00 01", 65))])
        self.assertEqual(self.poll(provider, FakeDevice((65, 65, 0), [reply[:22] + b"\x03" + reply[23:]]),
                                   selected), [])
        for changes in ({"product_string": "ZH980"}, {"huafenda_device_info_verified": False}):
            other = FakeDevice((65, 65, 0), [reply])
            self.assertEqual(self.poll(provider, other, {**selected, **changes}), [])
            self.assertEqual(other.opened, [])

    def test_v98_pro_v4_reads_direct_report_for_each_receiver(self):
        request = report("09 87 00 00 01", 63) + b"\x6e"
        connected = report("09 87 00 00 01 00 02 60 10", 64)
        asleep = report("09 87 00 00 01 00 02 00", 64)
        for provider in (readers.VgnV98ProV4Provider, readers.VgnV98ProV4AlternateProvider,
                         readers.VgnV98ProV4TimiProvider):
            with self.subTest(receiver=provider.receiver):
                selected = row(provider, vgn_v98_pro_v4_report_id=9)
                device = FakeDevice((64, 64, 0), [request, asleep, connected])
                status, = self.poll(provider, device, selected)
                self.assertEqual((status.name, status.level, status.charging_known), (provider.device_name, 96, False))
                self.assertEqual(device.writes, [("output", request)])
                unknown = FakeDevice((64, 64, 0), [connected])
                self.assertEqual(self.poll(provider, unknown, {**selected, "vgn_v98_pro_v4_report_id": None}), [])
                self.assertEqual(unknown.opened, [])

    def test_xiaomi_gaming_mouse_2_rejects_echo_and_uses_wireless_feature(self):
        provider = readers.XiaomiGamingMouse2Provider
        sample = report("05 01 00 16 03 02 4E 1C", 64)
        device = FakeDevice((64, 64, 64), [sample])
        with patch.object(readers.time, "sleep"):
            status, = self.poll(provider, device, row(provider))
            self.assertEqual((status.level, status.charging), (78, True))
            self.assertEqual(device.writes, [("feature", report("05 01 16", 64))])
            echo = FakeDevice((64, 64, 64), [report("05 01 16", 64)])
            self.assertEqual(self.poll(provider, echo, row(provider)), [])

    def test_ak820_max_plus_passively_keeps_last_real_sample(self):
        records = ({"path": b"passive", "ajazz_ak820_max_plus_report_verified": True},)
        device = FakeDevice((9, 0, 0), pending=[
            bytes.fromhex("AA 55 CC 33 0E 4E 01 00"),
            bytes.fromhex("AA 55 CC 33 0E FF 01 00"),
        ])
        with patch.object(device, "open_path") as opened:
            hid = SimpleNamespace(enumerate=lambda *_: records, device=lambda: device)
            with patch.object(readers, "hid", hid):
                provider = readers.AjazzAk820MaxPlusProvider(None)
                status, = provider.poll()
                same, = provider.poll()
                self.assertEqual((status.level, status.charging_known), (78, False))
                self.assertEqual(same.ui_params, status.ui_params)
                opened.assert_called_once_with(b"passive", read_only=True)
                self.assertEqual(device.writes, [])

    def test_mchose_1015_names_verified_keyboard_and_rejects_other_models(self):
        provider = readers.Mchose1015KeyboardProvider
        payload = bytes.fromhex("37 38 23 20 00 00 00 00 00 00 01 00 55") + bytes(7)
        frame = bytes.fromhex("4D 01 01 14 00 09 00 00") + payload
        reply = (frame + bytes((readers.mchose._mc_xor(frame[2:]),))).ljust(64, b"\0")
        for model in ("K87 V3", "G98 V3", "G87 V3"):
            with self.subTest(model=model):
                device = FakeDevice((64, 64, 0), [reply])
                status, = self.poll(provider, device, row(provider, product_string=f"MCHOSE {model} 2.4G"))
                self.assertEqual((status.name, status.level), (f"迈从 {model}", 85))
        wrong = FakeDevice((64, 64, 0), [reply])
        self.assertEqual(self.poll(provider, wrong, row(provider, product_string="MCHOSE G87 V2 2.4G")), [])
        self.assertEqual(wrong.writes, [])

    def test_wh80_uses_active_profile_and_keeps_charging_unknown(self):
        reader = readers.NuphyWh80Provider
        # 按 FerrisPulse 的字段布局构造 2 号配置与 57% 回包，覆盖 Windows 移除零 Report ID。
        mode = report("AA 04 00 00 00 00 00 00 02", 64)
        battery = report("AA 05 00 00 00 00 00 00 B9", 64)
        device = FakeDevice((65, 65, 0), [mode, battery])
        control = {"usage_page": 1, "usage": 0}
        status, = self.poll(reader, device, row(reader, **control))
        self.assertEqual((status.level, status.charging_known), (57, False))
        self.assertEqual(device.writes, [
            ("output", report("00 55 04 00 10 10 00 00 00", 65)),
            ("output", report("00 55 05 00 A1 01 A0 00 00", 65)),
        ])
        wired = FakeDevice((65, 65, 0), [mode, battery])
        self.assertEqual(self.poll(reader, wired, row(reader, product_id=0xA011, **control)), [])
        self.assertEqual(wired.writes, [])
        alternate = FakeDevice((65, 65, 0), [mode, battery])
        self.assertEqual(self.poll(reader, alternate, row(reader, usage_page=0xFF70, usage=0x71)), [])
        self.assertEqual(alternate.writes, [])
        echo = FakeDevice((65, 65, 0), [report("55 04 00 10 10", 64)])
        self.assertEqual(self.poll(reader, echo, row(reader, **control)), [])
        self.assertEqual(len(echo.writes), 1)

    def test_k7_v2_ultra_plus_reuses_mhub_0900_with_exact_descriptor(self):
        reader = readers.MchoseK7V2UltraPlusProvider
        payload = bytes.fromhex("37 38 26 40") + bytes(7) + bytes((1, 78))
        packet = bytes.fromhex("4D 01 01 0D 00 09 00 00") + payload
        checksum = 0
        for value in packet[2:]:
            checksum ^= value
        valid = (packet + bytes((checksum,))).ljust(64, b"\0")
        device = FakeDevice((64, 64, 0), [valid])
        status, = self.poll(reader, device, row(reader))
        self.assertEqual((status.level, status.charging, status.kind), (78, True, "keyboard"))
        self.assertEqual(device.writes, [("output", report("4D 01 01 00 00 09 00 00 08", 64))])
        unverified = FakeDevice((64, 64, 0), [valid])
        self.assertEqual(self.poll(reader, unverified, row(reader, mchose_k7_1014_verified=False)), [])
        self.assertEqual(unverified.writes, [])

    def test_sonix_ak980_and_ganss_use_distinct_wireless_identities(self):
        cases = (
            (readers.AjazzAk980V2Provider, "AJAZZ AK980 V2 2.4G"),
            (readers.GanssGs3104tProProvider, "GS3104T-PRO 2.4G"),
        )
        for reader, product in cases:
            with self.subTest(product=product):
                device = FakeDevice((33, 33, 0), [report("20 01 00 64", 32)])
                status, = self.poll(reader, device, row(reader, product_string=product))
                self.assertEqual((status.level, status.kind, status.charging_known), (100, "keyboard", False))
                request = report("00 20 01", 32) + b"\x21"
                self.assertEqual(device.writes, [("output", request)])
                wrong = FakeDevice((33, 33, 0))
                self.assertEqual(self.poll(reader, wrong, row(reader, product_string="2.4G Dongle")), [])
                self.assertEqual(wrong.writes, [])

    def test_vgn_turbo_plus_reads_only_the_kc2_status_report(self):
        for reader in (readers.VgnDragonfly3TurboPlusProvider, readers.VgnF1V5TurboPlusProvider):
            with self.subTest(receiver=reader.receiver):
                # #856 公布的 KC2 状态回包，Turbo+ 的端点须先通过描述符检查。
                reply = bytes.fromhex("b40600222262900178054006080700199106040a3f10a400000000bb0000010404040404040404040410a4010001020304050705ff0197010000060000db0100")
                device = FakeDevice((64, 64, 0), [reply])
                status, = self.poll(reader, device, row(reader))
                self.assertEqual((status.level, status.charging_known), (63, False))
                self.assertEqual(device.writes, [("output", report("B3 06", 64))])
                rejected = FakeDevice((64, 64, 0), [reply])
                self.assertEqual(self.poll(reader, rejected, row(reader, vgn_turbo_plus_kc2_verified=False)), [])
                self.assertEqual(rejected.writes, [])

    def test_vgn_f2_turbo_plus_uses_its_own_online_and_battery_commands(self):
        reader = readers.VgnF2TurboPlusProvider
        online = report("08 03 00 00 00 04 01", 17)
        battery = report("08 04 00 00 00 04 45 01 0F A0", 17)
        device = FakeDevice((17, 17, 0), [online, battery])
        status, = self.poll(reader, device, row(reader))
        self.assertEqual((status.level, status.charging, status.charging_known), (69, True, True))
        self.assertEqual(device.writes, [
            ("output", report("08 03", 16) + b"\x4A"),
            ("output", report("08 04", 16) + b"\x49"),
        ])
        offline = FakeDevice((17, 17, 0), [report("08 03 00 00 00 04", 17)])
        self.assertEqual(self.poll(reader, offline, row(reader)), [])
        self.assertEqual(offline.writes, device.writes[:1])

    def test_l8_tlv_uses_paired_mouse_identity_and_skips_unsolicited_packets(self):
        # 原始反馈提供记录结构和 100% 读数，用可核对的结构组合回放。
        reply = report("A1 02 04 01 00 38 02 11 43 00 9B 36 02 13 41 42 43 00 02 25 64 02 26 01", 64)
        device = FakeDevice((64, 64, 0), [
            report("A1 50 04 01 00 38 02 25 64", 64),
            reply[:8] + b"\x44" + reply[9:],
            reply,
        ])
        status, = self.poll(L8, device, row(L8, interface_number=-1))
        self.assertEqual((status.level, status.charging_known), (100, False))
        self.assertEqual(device.writes, [("output", report("A0 02", 64))])
        self.assertEqual(device.closed, 1)

    def test_l8_rejects_unrecognized_record_and_invalid_battery(self):
        for reply in (
            "A1 02 04 01 00 38 02 11 43 00 9B 36 02 43 02 25 12",
            "A1 02 04 01 00 38 02 11 43 00 9B 36 02 25 65",
            "A1 02 04 01 00 38 02 25 01 02 25 64",
            "A1 02 04 01 00 38 02 25 15",
        ):
            with self.subTest(reply=reply):
                device = FakeDevice((64, 64, 0), [report(reply, 64)])
                self.assertEqual(self.poll(L8, device, row(L8)), [])

    def test_l8_valid_prefix_survives_unknown_trailing_record_and_feature_caps(self):
        reply = report("A1 02 04 01 00 38 02 11 43 00 9B 36 02 25 64 02 27 01", 64)
        device = FakeDevice((64, 64, 64), [reply])
        status, = self.poll(L8, device, row(L8))
        self.assertEqual(status.level, 100)

    def test_dragonfly_ignores_wrong_protocol_and_wired_sentinel(self):
        device = FakeDevice((65, 65, 0), [
            report("55 30 A5 2E 0A 00 00 00 4A 00", 64),
            report("AA 30 A5 2E 0A 00 00 00 4A 01", 64),
            report("AA 30 A5 2E 0A 00 00 00 00 00", 64),
            report("AA 30 A5 2E 0A 00 00 00 4A 00", 64),
        ])
        status, = self.poll(DRAGONFLY, device, row(DRAGONFLY),
                            row(DRAGONFLY, path=b"3-se", product_id=0x1A01))
        self.assertEqual((status.level, status.charging, status.charging_known), (74, False, True))
        self.assertEqual(device.writes, [("output", report("00 55 30 A5 2E 2E", 65))])
        self.assertEqual(device.opened, [b"control"])

    def test_interrupt_read_drains_old_valid_reply_and_bounds_unrelated_frames(self):
        stale = report("AA 30 A5 2E 0A 00 00 00 11 00", 64)
        fresh = report("AA 30 A5 2E 0A 00 00 00 4A 00", 64)
        other = report("AA 31 A5 2E 0A 00 00 00 4A 00", 64)
        device = FakeDevice((65, 65, 0), [fresh], pending=[stale])
        status, = self.poll(DRAGONFLY, device, row(DRAGONFLY))
        self.assertEqual(status.level, 74)
        self.assertEqual([r[2] for r in device.reads[:2]], [0, 0])
        self.assertGreater(device.reads[2][2], 0)
        device = FakeDevice((65, 65, 0), [fresh], pending=[other] * 4 + [stale])
        self.assertEqual(self.poll(DRAGONFLY, device, row(DRAGONFLY)), [])
        self.assertEqual(sum(r[2] == 0 for r in device.reads), 4)
        self.assertEqual(device.writes, [])
        device = FakeDevice((65, 65, 0), [other] * 8 + [fresh])
        self.assertEqual(self.poll(DRAGONFLY, device, row(DRAGONFLY)), [])
        self.assertEqual(sum(r[2] > 0 for r in device.reads), 8)

    def test_dareu_feature_retries_wrong_address_and_checks_battery_fields(self):
        invalid_address = report("00 12 03 07 81 00 00 00 5F 64", 65)
        invalid_full_scale = report("00 12 03 07 80 00 00 00 5F FF", 65)
        valid = report("00 12 03 07 80 00 00 00 5F 64", 65)
        device = FakeDevice((0, 0, 65), [invalid_address, invalid_full_scale, valid])
        status, = self.poll(EK87, device, row(EK87), row(EK87, b"input-only", interface_number=2))
        self.assertEqual((status.level, status.charging, status.charging_known), (95, False, True))
        self.assertEqual(device.writes, [("feature", report("00 10 03 07 80", 65))] * 3)
        self.assertEqual(device.reads, [("feature", 0, 65)] * 3)
        self.assertEqual(device.closed, 1)

    def test_dareu_preserves_unknown_charging_and_limits_retries(self):
        valid = report("00 12 03 07 80 00 00 02 5F 64", 65)
        device = FakeDevice((0, 0, 65), [valid])
        status, = self.poll(EK87, device, row(EK87))
        self.assertEqual((status.level, status.charging_known), (95, False))
        device = FakeDevice((0, 0, 65), [b""] * 3 + [valid])
        self.assertEqual(self.poll(EK87, device, row(EK87)), [])
        self.assertEqual(len(device.writes), 3)

    def test_ipi_qi_pro_checks_online_and_reads_only_matching_battery_response(self):
        provider = readers.IpiQiProProvider

        def frame(prefix):
            body = report(prefix, 16)
            return body + bytes(((0x55 - sum(body)) & 0xFF,))

        online_request = frame("08 03")
        power_request = frame("08 04")
        asleep = FakeDevice((17, 17, 0), [online_request])
        self.assertEqual(self.poll(provider, asleep, row(provider)), [])
        self.assertEqual(asleep.writes, [("output", online_request)])

        level = frame("08 04 00 00 00 00 53 01 0F B4")
        device = FakeDevice((17, 17, 0), [
            online_request, frame("08 03 00 00 00 00 01 00 02 03"),
            power_request, frame("08 04 01 00 00 00 53 01 0F B4"),
            level[:-1] + bytes((level[-1] ^ 1,)), level,
        ])
        status, = self.poll(provider, device, row(provider),
                            row(provider, b"feature-only", usage_page=0xFF04))
        self.assertEqual((status.level, status.charging, status.charging_known), (83, True, True))
        self.assertEqual(device.writes, [("output", online_request), ("output", power_request)])
        self.assertEqual(device.opened, [b"control"])

    def test_dragonfly_se_rejects_echo_and_wired_report_and_never_infers_charging(self):
        provider = readers.VgnDragonfly3SeProvider
        request = report("00 55 30", 65)
        device = FakeDevice((65, 65, 0), [
            request[1:],
            report("AA 30 A5 2E 0A 00 00 00 4A 01", 64),
            report("AA 30 A5 2E 0A 00 00 00 65 00", 64),
            report("AA 30 A5 2E 0A 00 00 00 4A 00", 64),
        ])
        status, = self.poll(provider, device, row(provider), row(DRAGONFLY, b"pro"))
        self.assertEqual((status.level, status.charging_known), (74, False))
        self.assertEqual(device.writes, [("output", request)])

    def test_apex5_displays_battery_tiers_and_charging_sentinel(self):
        provider = readers.FlydigiApex5Provider
        motion = report("04 5A A5 EF", 32)
        for raw, expected in (("05", (100, False, "about 100%")),
                              ("04", (80, False, "about 80%")),
                              ("16", (None, True, ""))):
            with self.subTest(raw=raw):
                device = FakeDevice((32, 32, 0), [motion] * 20 + [
                    report("04 5A A5 01 02 00 80 02 00 00 00 00 04", 32),
                    report("04 5A A5 01 01 00 82 02 00 00 00 00 04", 32),
                    report("04 5A A5 01 01 00 80 02 00 00 00 00 06", 32),
                    report(f"04 5A A5 01 01 00 80 02 00 00 00 00 {raw}", 32),
                ], pending=[motion] * 20)
                status, = self.poll(provider, device, row(provider),
                                    row(provider, b"dock", usage_page=0xFFEE))
                self.assertEqual((status.level, status.charging, status.approx), expected)
                self.assertEqual(device.opened, [b"control"])
                self.assertEqual(device.writes, [("output", report("03 5A A5 01 02 03", 32))])

    def test_delta_ii_reads_battery_and_charging_separately(self):
        provider = readers.RogDeltaIiProvider
        offline = report("CC 12 07 00 00 FF AA", 64)
        level = report("CC 12 07 00 00 05 4F 1E 01 00", 64)
        for charge_reply, expected in ((report("CC 12 08 00 00 01", 64), (True, True)),
                                       (report("CC 12 08 00 00 00", 64), (False, True)),
                                       (report("CC 12 08 00 00 FF AA", 64), (False, False))):
            with self.subTest(charge_reply=charge_reply):
                device = FakeDevice((64, 64, 0), [level, charge_reply])
                status, = self.poll(provider, device, row(provider))
                self.assertEqual(status.level, 79)
                self.assertEqual((status.charging, status.charging_known), expected)
                self.assertEqual(device.writes, [("output", report("CC 12 07", 64)),
                                                 ("output", report("CC 12 08", 64))])
        device = FakeDevice((64, 64, 0), [offline])
        self.assertEqual(self.poll(provider, device, row(provider)), [])
        self.assertEqual(len(device.writes), 1)

    def test_xiaomi_mouse_uses_unnumbered_reports_and_rejects_sleep(self):
        reader = readers.XiaomiMouse4ProProvider
        device = FakeDevice((33, 33, 0), [
            report("00 16 02 01 00", 32),
            report("00 16 01 01 64", 32),
            report("00 16 02 01 55", 32),
        ])
        status, = self.poll(reader, device, row(reader))
        self.assertEqual((status.level, status.charging_known), (85, False))
        self.assertEqual(device.writes, [("output", report("00 00 16", 33))])

    def test_cetra_uses_lower_earbud_reading_and_ignores_case_capacity(self):
        reader = readers.RogCetraSpeedNovaProvider
        device = FakeDevice((64, 64, 0), [
            report("CC 12 07 00 00 FF AA", 64),
            report("CC 12 07 00 00 05 50 42 11", 64),
            report("CC 12 08 00 00 02", 64),
        ])
        status, = self.poll(reader, device, row(reader))
        self.assertEqual((status.level, status.charging, status.charging_known), (66, True, True))
        self.assertEqual(device.writes, [("output", report("CC 12 07", 64)),
                                         ("output", report("CC 12 08", 64))])

    def test_atk_headset_checks_input_length_and_rejects_disconnected(self):
        reader = readers.AtkN9V2UltraProvider
        device = FakeDevice((22, 64, 0), [
            report("55 65 64 1A", 22), report("55 65 4A 03", 64), report("55 65 49 03", 22),
        ])
        status, = self.poll(reader, device, row(reader))
        self.assertEqual((status.level, status.charging), (73, True))
        self.assertEqual(device.writes, [("output", report("55 65 01", 64))])

    def test_s9_pro_uses_feature_reply_with_ack_and_charging_bit(self):
        reader = readers.EweadnS9ProProvider
        request = report("03 20 50 00 00 4F 81", 64)
        for reply, expected in ((report("03 50 00 00 00 01 C9", 16), (73, True)),
                                (report("03 50 00 07 00 01 49", 64), (73, False)),
                                (report("03 50 01 07 00 01 49", 64), None),
                                (request, None)):
            with self.subTest(reply=reply):
                device = FakeDevice((0, 0, 64), [reply])
                with patch.object(readers.time, "sleep"):
                    statuses = self.poll(reader, device, row(reader, usage_page=0xFF06, usage=1))
                self.assertEqual([(s.level, s.charging) for s in statuses], [expected] if expected else [])
                self.assertEqual(device.writes, [("feature", request)])
                self.assertEqual(device.reads, [("feature", 3, 64)])

    def test_stinger_core_rejects_offline_receiver_and_estimates_voltage(self):
        reader = readers.HyperXStingerCoreProvider
        request = report("FF 07 00 FD 04 00 00 02 82 03 05 29 0F 00 00 03 68 10 00 00", 32)
        offline = FakeDevice((0, 0, 32), [report("FF 05", 32)])
        with patch.object(readers.time, "sleep"):
            self.assertEqual(self.poll(reader, offline, row(reader)), [])
        self.assertEqual(offline.writes, [("feature", request)])
        device = FakeDevice((0, 0, 32), [
            request, report("FF 01 00", 32),
            report("FF 05 00 00 00 00 00 00 00 00 00 01", 32),
            report("FF 12 05 00 00 00 00 00 00 03 00 FF FF", 32),
            report("FF 12 05 00 00 00 00 00 00 03 00 42 0F", 32),
        ])
        with patch.object(readers.time, "sleep"):
            status, = self.poll(reader, device, row(reader))
        self.assertEqual((status.level, status.charging, status.approx), (70, False, "about 70%"))
        self.assertEqual(device.writes, [("feature", request),
                                         ("feature", report("FF 07 00 FD 04 0C F1 02 01 04 F0 0C", 32))])

    def test_vgn_s99_reads_only_the_s99_on_its_shared_receiver_id(self):
        reader = readers.VgnS99Provider
        request = report("04 00 00 1A 06", 64)
        device = FakeDevice((64, 64, 0), [request, report("04 00 00 1A 06 00 00 00 5D", 64)])
        other = row(reader, b"other-keyboard", product_string="VGN N75 PRO 2.4G Dongle")
        status, = self.poll(reader, device, other, row(reader))
        self.assertEqual((status.level, status.charging_known), (93, False))
        self.assertEqual(device.opened, [b"control"])
        self.assertEqual(device.writes, [("output", request)])

    def test_k7_ultra_requires_two_matching_short_report_replies(self):
        reader = readers.MchoseK7UltraProvider
        request = bytes.fromhex("11 F9") + bytes((0xFF,)) * 19
        body = bytes.fromhex("37 38 18 40 05 00 00 00 09 56 01")
        reply = bytes.fromhex("11 F9") + bytes(value ^ 0xFF for value in body) + bytes(8)
        device = FakeDevice((0, 0, 21), [reply, request, reply, reply])
        wrong_product = row(reader, b"other", product_string="MCHOSE K7 V2 Ultra+")
        with patch.object(readers.time, "sleep"):
            status, = self.poll(reader, device, wrong_product, row(reader))
        self.assertEqual((status.level, status.charging), (86, True))
        self.assertEqual(device.writes, [("feature", request)] * 4)
        self.assertEqual(device.opened, [b"control"])

    def test_in9_nearlink_keeps_a_read_only_handle_and_ignores_transition_zero(self):
        provider = readers.InphicIn9NearlinkProvider
        device = FakeDevice((64, 0, 0))
        opened = []
        device.open_path = lambda path, *, read_only=False: opened.append((path, read_only))
        metadata = {
            "path": b"control", "vendor_id": 0x7768, "product_id": 0x642C,
            "interface_number": 1, "usage_page": 0xFFB2, "usage": 1,
            "inphic_in9_report_verified": True,
        }
        rows = [dict(metadata, inphic_in9_report_verified=False)]
        hid = SimpleNamespace(enumerate=lambda *_: rows, device=lambda: device)
        reader = provider(None)
        with patch.object(readers, "hid", hid), patch.object(readers.time, "monotonic", return_value=45):
            self.assertEqual(reader.poll(), [])
            self.assertEqual(opened, [])
            rows[0] = metadata
            self.assertEqual(reader.poll(), [])
            device.pending.extend([
                report("06 FA 03 00 00 03 5A 00", 64),
                report("06 FA 03 00 00 03 00 00", 64),
                report("06 00 03 00 00 03 64 00", 64),
            ])
            status, = reader.poll()
            self.assertEqual((status.level, status.charging_known), (90, False))
            self.assertEqual(status.ui_params["daozai_observed"], 45)
        with patch.object(readers, "hid", hid), patch.object(readers.time, "monotonic", return_value=70):
            cached, = reader.poll()
            self.assertEqual(cached.ui_params["daozai_observed"], 45)
            rows.append(dict(metadata, path=b"duplicate"))
            self.assertEqual(reader.poll(), [])
        self.assertEqual(opened, [(b"control", True)])
        self.assertEqual(device.writes, [])
        self.assertEqual(device.closed, 1)

    def test_aula_f87_pro_v2d_checks_exact_sonix_identity_and_status_page(self):
        provider = readers.AulaF87ProV2DProvider
        status_page = bytearray(report("55 10 18 00", 32))
        status_page[25] = 82
        other_page = status_page.copy()
        other_page[3] = 0x18
        asleep = status_page.copy()
        asleep[25] = 0
        device = FakeDevice((33, 33, 0), [other_page, asleep, status_page])
        sibling = row(provider, b"sibling", product_string="2.4G Dongle")
        status, = self.poll(provider, device, sibling, row(provider))
        self.assertEqual((status.level, status.kind, status.charging_known), (82, "keyboard", False))
        self.assertEqual(device.opened, [b"control"])
        self.assertEqual(device.writes, [("output", report("00 AA 10 18 00", 33))])

    def test_v87_pro_v2_uses_the_descriptors_report_id_and_read_battery_command(self):
        provider = readers.VgnV87ProV2Provider
        metadata = row(provider, vgn_v87_pro_v2_report_id=9)
        request = report("09 87 00 00 01", 63) + b"\x6E"
        device = FakeDevice((64, 64, 0), [
            request,
            report("04 87 00 00 01 00 02 61 00", 64),
            report("09 87 00 00 01 00 02 61 10", 64),
        ])
        self.assertEqual(self.poll(provider, device, dict(metadata, vgn_v87_pro_v2_report_id=None)), [])
        self.assertEqual(self.poll(provider, device, dict(metadata, interface_number=2)), [])
        self.assertEqual(self.poll(provider, device, metadata, dict(metadata, path=b"duplicate")), [])
        self.assertEqual(device.opened, [])
        status, = self.poll(provider, device, metadata)
        self.assertEqual((status.level, status.kind, status.charging), (97, "keyboard", True))
        self.assertEqual(device.writes, [("output", request)])

    def test_hecate_g4m_pro_uses_the_vendor_battery_query_and_rejects_error_status(self):
        provider = readers.HecateG4mProProvider
        request = report("04 20 00 1A 06", 64)
        device = FakeDevice((64, 64, 0), [
            request,
            report("04 00 00 1A 06 00 00 FF 58", 64),
            report("04 00 00 1A 06 00 00 00 58", 64),
        ])
        self.assertEqual(self.poll(provider, device, row(provider, product_string="HECATE G3M PRO")), [])
        self.assertEqual(device.opened, [])
        status, = self.poll(provider, device, row(provider))
        self.assertEqual((status.level, status.kind, status.charging_known), (88, "mouse", False))
        self.assertEqual(device.writes, [("output", request)])

    def test_new_readers_require_the_report_descriptor_and_unambiguous_collection(self):
        for provider in (readers.IpiQiProProvider, readers.VgnDragonfly3SeProvider,
                         readers.FlydigiApex5Provider,
                         readers.RogDeltaIiProvider, readers.RogCetraSpeedNovaProvider,
                         readers.XiaomiMouse4ProProvider, readers.AtkN9V2UltraProvider,
                         readers.EweadnS9ProProvider, readers.HyperXStingerCoreProvider,
                         readers.AtkNanoMProvider, readers.MchoseK7UltraProvider,
                         readers.AulaF87ProV2DProvider, readers.HecateG4mProProvider):
            with self.subTest(provider=provider.name):
                device = FakeDevice((0, 0, 0))
                self.assertEqual(self.poll(provider, device,
                                           row(provider, **{provider.report_proof: False})), [])
                self.assertEqual(self.poll(provider, device,
                                           row(provider), row(provider, b"second")), [])
                self.assertEqual(device.opened, [])
                self.assertEqual(device.writes, [])

    def test_all_reject_ambiguous_collections_and_wrong_report_lengths_without_writes(self):
        for provider in (L8, DRAGONFLY, EK87):
            with self.subTest(provider=provider.name):
                device = FakeDevice((1, 1, 1))
                self.assertEqual(self.poll(provider, device, row(provider), row(provider, b"duplicate")), [])
                self.assertEqual(device.opened, [])
                self.assertEqual(self.poll(provider, device, row(provider)), [])
                self.assertEqual(device.opened, [b"control"])
                self.assertEqual(device.writes, [])
                self.assertEqual(device.closed, 1)

    def test_shared_ids_with_different_or_missing_identity_are_never_opened(self):
        for provider in (L8, DRAGONFLY, EK87):
            for wrong_string in (None, "other USB device"):
                with self.subTest(provider=provider.name, value=wrong_string):
                    device = FakeDevice(provider.report_lengths)
                    wrong = row(provider, **{provider.identity_string[0]: wrong_string})
                    self.assertEqual(self.poll(provider, device, wrong), [])
                    self.assertEqual(device.opened, [])
                    self.assertEqual(device.writes, [])

    def test_only_exact_usb_parent_is_opened_when_two_identical_receivers_present(self):
        a, b = [Receiver(*DRAGONFLY.receiver, rf"USB\VID_391D&PID_1A03\{suffix}")
                for suffix in ("FIRST", "SECOND")]
        devices = {
            receiver.identity: FakeDevice((65, 65, 0), [
                report(f"AA 30 A5 2E 0A 00 00 00 {percentage:02X} 00", 64),
            ])
            for receiver, percentage in ((a, 74), (b, 89))
        }
        windows = SimpleNamespace(
            paths_by_receiver=lambda items: {r.identity: (r.identity,) for r in items},
            parent_for=lambda path: path,
            metadata=lambda path, root: row(DRAGONFLY, path.encode()),
        )
        transport = SimpleNamespace(invoke=lambda action, _: action(),
                                    device=lambda: devices[gate.local.scope.root.identity])
        gate = Gateway(transport, windows)
        hid = ModuleType("hid")
        gate.install(hid)
        gate.update([a, b])
        with patch.object(readers, "hid", hid):
            statuses = ScopedProvider(DRAGONFLY, gate).poll()
        engine = Engine.__new__(Engine)
        engine.gate, engine.observed = gate, {}
        projected = engine.project(statuses, {s.key for s in statuses})
        self.assertEqual([(item["usb_instance"], item["level"]) for item in projected],
                         [(a.instance, 74), (b.instance, 89)])
        self.assertNotEqual(projected[0]["key"], projected[1]["key"])


if __name__ == "__main__":
    unittest.main()
