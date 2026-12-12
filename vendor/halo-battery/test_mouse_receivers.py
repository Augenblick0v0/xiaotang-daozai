"""雷柏和 VGN 实测接收器回包及 HID 路由测试。"""

from collections import deque
import sys
from types import ModuleType, SimpleNamespace
import unittest
from unittest.mock import patch

from worker import Engine, Gateway, Receiver, ScopedProvider

with patch.dict(sys.modules, {"hid": ModuleType("hid")}):
    import mouse_receivers
    from providers import hyperx_cloud3s, moondrop, rapoo


RAPOO_REPLY = bytes.fromhex("01 01 5E") + bytes(28)
VGN_REPLY = bytes.fromhex("08 04 00 00 00 02 5F 00 10 05 00 00 00 00 00 00 D3")
VGN_QUERY = bytes.fromhex("08 04") + bytes(14) + b"\x49"


class FakeDevice:
    def __init__(self, output_size, input_size, replies):
        self.caps = {"input": input_size, "output": output_size}
        self.replies = deque(replies)
        self.opened = []
        self.open_read_only = []
        self.writes = []
        self.reads = []
        self.closed = 0

    def open_path(self, path, *, read_only=False):
        self.opened.append(path)
        self.open_read_only.append(read_only)

    def close(self):
        self.closed += 1

    def get_report_lengths(self):
        return self.caps

    def write(self, data):
        self.writes.append(bytes(data))
        return len(data)

    def read(self, size, timeout_ms):
        self.reads.append(("interrupt", size, timeout_ms))
        return self.replies.popleft() if self.writes and self.replies else b""

    def get_input_report(self, report_id, size):
        self.reads.append(("input_report", report_id, size))
        reply = self.replies.popleft() if self.replies else b""
        if isinstance(reply, OSError):
            raise reply
        return reply


def metadata(vid, pid, page, usage, path="control", interface=1):
    return {"path": path.encode(), "vendor_id": vid, "product_id": pid, "interface_number": interface,
            "usage_page": page, "usage": usage, "product_string": (
                "Rapoo Gaming Device" if vid == 0x24AE else "VGN Mouse 2.4G Receiver"
            )}


class MouseReceiversTests(unittest.TestCase):
    def test_aw610m_uses_interrupt_reports_on_the_confirmed_wireless_interface(self):
        status_reply = bytes.fromhex("00 C0 0A 04 00 01 46 01 00 EC 02 42") + bytes(53)
        unready = bytes.fromhex("00 C0 0A 03 00 01 FA 03")
        rows = [
            metadata(0x0461, 0x4EC0, 0xFF00, 1, "battery", 2),
            metadata(0x0461, 0x4EC0, 1, 2, "mouse", 0),
            metadata(0x0461, 0x4E9D, 0xFF00, 1, "cable", 2),
        ]
        device = FakeDevice(65, 65, [unready, status_reply[1:]])
        device.caps["feature"] = 0
        gateway = SimpleNamespace(enumerate=lambda *_: rows, device=lambda: device)
        with patch.object(mouse_receivers, "hid", gateway):
            provider = mouse_receivers.AlienwareAw610mProvider()
            result, = provider.poll()
            self.assertEqual((result.name, result.level, result.charging, result.kind),
                             ("Alienware AW610M", 66, True, "mouse"))
            self.assertEqual(device.opened, [b"battery"])
            self.assertEqual(device.writes, [bytes.fromhex("00 C0 0A") + bytes(62)])
            self.assertEqual(device.closed, 1)
            rows.append(dict(rows[0], path=b"duplicate"))
            self.assertEqual(provider.poll(), [])
            self.assertEqual(device.opened, [b"battery"])

    def test_mt760mini_reads_the_reported_connection_only(self):
        row = metadata(0x24AE, 0x1871, 0xFF00, 0x000E)
        device = FakeDevice(32, 32, [bytes.fromhex("BA 01 01 2D") + bytes(28)])
        hid = SimpleNamespace(enumerate=lambda *_: [row], device=lambda: device)
        with patch.object(mouse_receivers, "hid", hid), patch.object(mouse_receivers, "sleep"):
            provider = mouse_receivers.RapooMt760MiniProvider()
            self.assertEqual(provider.poll(), [])
            row["rapoo_ba_report_verified"] = True
            status, = provider.poll()
            self.assertEqual((status.name, status.level, status.charging), ("雷柏 MT760mini", 45, False))
            self.assertEqual(device.writes, [bytes.fromhex("BA A5 AA") + bytes(29)])
            row["interface_number"] = 0
            self.assertEqual(provider.poll(), [])
            self.assertEqual(len(device.writes), 1)

    def test_em905_pairs_only_verified_collections_and_reports_coarse_charge(self):
        cmd = metadata(0x25A7, 0xFA93, 0xFF02, 2, "cmd")
        rep = metadata(0x25A7, 0xFA93, 0xFF01, 0, "rep")
        rows = [cmd, rep]
        hid = SimpleNamespace(enumerate=lambda *_: rows)
        frame = bytes.fromhex("09 04 00 00 00 02 09 00 00 00 00 00 00 00 00 00 3D")
        with patch.object(mouse_receivers, "hid", hid):
            provider = mouse_receivers.DareuEm905Provider()
            with patch.object(provider, "_read", return_value=mouse_receivers.areson.parse_reply(frame)) as read:
                self.assertEqual(provider.poll(), [])
                cmd["em905_report_verified"] = rep["em905_report_verified"] = True
                status, = provider.poll()
                self.assertEqual((status.name, status.level, status.charging, status.approx), ("达尔优 EM905 双模", 90, False, "about 90%"))
                rows.append(dict(cmd, path=b"other"))
                self.assertEqual(provider.poll(), [])
                rows.pop()
                cmd["product_id"] = 0xFA94
                self.assertEqual(provider.poll(), [])
                read.assert_called_once_with(b"cmd", b"rep")

    def test_gm01_uses_the_battery_collection_and_leaves_charging_unknown(self):
        response = bytes.fromhex("4B 80 27 06 00 00 00 00 01 32") + bytes(54)
        device = FakeDevice(64, 64, [b"\x54" + bytes(63), response])
        controls = [dict(path=b"volume", gm01_report_verified=False),
                    dict(path=b"battery", gm01_report_verified=True)]
        hid = SimpleNamespace(enumerate=lambda *_: controls, device=lambda: device)
        with patch.object(moondrop, "hid", hid):
            result, = moondrop.MoondropProvider().poll()
            self.assertEqual((result.level, result.charging_known), (50, False))
            self.assertEqual(device.opened, [b"battery"])
            self.assertEqual(device.writes, [bytes.fromhex("4B 80 27 00") + bytes(60)])
            controls.append(dict(path=b"duplicate", gm01_report_verified=True))
            self.assertEqual(moondrop.MoondropProvider().poll(), [])
            self.assertEqual(device.opened, [b"battery"])
        for invalid in (response[:9], response[:8] + b"\x00" + response[9:],
                        response[:3] + b"\xFF" + response[4:]):
            self.assertIsNone(moondrop.parse_battery(invalid))

    def test_rapoo_retries_control_input_and_accepts_windows_and_prefixed_reports(self):
        provider = mouse_receivers.RapooVt9AirProvider
        rows = [metadata(0x24AE, 0x1200, 0xFF00, 0x000E),
                metadata(0x24AE, 0x1200, 0xFF00, 0x000E, "wrong-interface", 0)]
        for frame in (RAPOO_REPLY, b"\xBA" + RAPOO_REPLY):
            with self.subTest(frame=frame):
                device = FakeDevice(32, 32, [OSError("无缓冲"), b"\x01\x00\x30", b"", b"", frame])
                hid = SimpleNamespace(enumerate=lambda *_: rows, device=lambda: device)
                with patch.object(mouse_receivers, "hid", hid), patch.object(mouse_receivers, "sleep"):
                    result, = provider().poll()
                self.assertEqual((result.level, result.charging), (94, False))
                self.assertEqual(device.opened, [b"control"])
                self.assertEqual(device.writes, [b"\xBA\x00\xAA\x00" + bytes(28)] * 2)
                self.assertEqual(device.reads, [("input_report", 0xBA, 32)] * 5)
                self.assertEqual(device.closed, 1)

    def test_rapoo_accepts_charging_but_refuses_other_status_or_oversized_level(self):
        rows = [metadata(0x24AE, 0x1200, 0xFF00, 0x000E)]
        for reply, expected in ((b"\xBA\x01\x02\x00", [(0, True)]),
                                (b"\x01\x01\x65", []), (b"\x00\x01\x5E", []),
                                (b"\x01\x00\x5E", []), (b"\x01\x01", [])):
            with self.subTest(reply=reply):
                device = FakeDevice(32, 32, [reply])
                hid = SimpleNamespace(enumerate=lambda *_: rows, device=lambda: device)
                with patch.object(mouse_receivers, "hid", hid), patch.object(mouse_receivers, "sleep"):
                    results = mouse_receivers.RapooVt9AirProvider().poll()
                self.assertEqual([(r.level, r.charging) for r in results], expected)
                self.assertLessEqual(len(device.writes), 6)

    def test_rapoo_accepts_verified_channel_without_a_product_string(self):
        row = metadata(0x24AE, 0x1200, 0xFF00, 0x000E)
        row.update(product_string=None, vt9_air_report_verified=True)
        device = FakeDevice(32, 32, [RAPOO_REPLY])
        hid = SimpleNamespace(enumerate=lambda *_: [row], device=lambda: device)
        with patch.object(mouse_receivers, "hid", hid), patch.object(mouse_receivers, "sleep"):
            result, = mouse_receivers.RapooVt9AirProvider().poll()
        self.assertEqual(result.level, 94)
        self.assertEqual(device.opened, [b"control"])

    def test_rapoo_resends_when_only_the_sixth_request_gets_a_reply(self):
        row = metadata(0x24AE, 0x1200, 0xFF00, 0x000E)

        class DelayedReply(FakeDevice):
            def get_input_report(self, report_id, size):
                return RAPOO_REPLY if len(self.writes) == 6 else b""

        device = DelayedReply(32, 32, [])
        hid = SimpleNamespace(enumerate=lambda *_: [row], device=lambda: device)
        with patch.object(mouse_receivers, "hid", hid), patch.object(mouse_receivers, "sleep"):
            result, = mouse_receivers.RapooVt9AirProvider().poll()
        self.assertEqual(result.level, 94)
        self.assertEqual(len(device.writes), 6)
        self.assertEqual({frame[1] for frame in device.writes}, {0})

    def test_rapoo_vt9_air_remembers_the_live_connection_and_recovers_after_it_changes(self):
        row = metadata(0x24AE, 0x1200, 0xFF00, 0x000E)
        device = FakeDevice(32, 32, [])
        hid = SimpleNamespace(enumerate=lambda *_: [row], device=lambda: device)
        provider = mouse_receivers.RapooVt9AirProvider()
        with patch.object(mouse_receivers, "hid", hid), patch.object(mouse_receivers, "sleep"):
            for connection, expected in ((0xA5, [0, 0xA5]), (0xA5, [0xA5]),
                                         (2, [0xA5, 0, 2]), (2, [2]), (0, [2, 0])):
                device.writes.clear()
                replies = iter([b"\x02\x00"] * 3 + [b"\x01\x02\x64"])
                device.get_input_report = lambda *_: (
                    next(replies) if device.writes[-1][1] == connection else b"\x00\x00"
                )
                status, = provider.poll()
                self.assertEqual((status.level, status.charging), (100, True))
                self.assertEqual([frame[1] for frame in device.writes], expected)

    def test_rapoo_retries_another_connection_on_the_next_poll_after_io_failure(self):
        row = metadata(0x24AE, 0x1200, 0xFF00, 0x000E)
        for failure in ("read-timeout", "write-error", "short-write"):
            with self.subTest(failure=failure):
                class Device(FakeDevice):
                    def write(self, data):
                        size = super().write(data)
                        if data[1] != 0x02 and failure == "write-error":
                            raise OSError("写入失败")
                        if data[1] != 0x02 and failure == "short-write":
                            return size - 1
                        return size

                    def get_input_report(self, report_id, size):
                        if self.writes[-1][1] != 0x02:
                            raise TimeoutError("读取超时")
                        return RAPOO_REPLY

                device = Device(32, 32, [])
                hid = SimpleNamespace(enumerate=lambda *_: [row], device=lambda: device)
                provider = mouse_receivers.RapooVt9AirProvider()
                with patch.object(mouse_receivers, "hid", hid), patch.object(mouse_receivers, "sleep"):
                    levels = [[r.level for r in provider.poll()] for _ in range(4)]
                    self.assertEqual(levels, [[], [], [94], [94]])
                    self.assertEqual([query[1] for query in device.writes], [0, 0xA5, 2, 2])
                    self.assertEqual(mouse_receivers.RapooVt9AirProvider().poll(), [])
                    self.assertEqual(device.writes[-1][1], 0)

    def test_cloud_iii_s_only_writes_to_query_collections(self):
        command = metadata(0x03F0, 0x02CC, 0xFF13, 1, "command", 3)
        notice = metadata(0x03F0, 0x02CC, 0x01C0, 1, "notice", 3)
        sender = FakeDevice(64, 64, [])
        listener = FakeDevice(0, 64, [])
        devices = iter([sender, listener])
        with patch.object(hyperx_cloud3s, "hid", SimpleNamespace(device=lambda: next(devices))):
            provider = hyperx_cloud3s.HyperXCloud3SProvider()
            handles = provider._open([notice, command])
            provider._path[0x02CC] = notice["path"]
            self.assertEqual(provider._send(0x02CC, handles, 0x06), command["path"])
            provider._close(handles)
        self.assertEqual(sender.open_read_only, [False])
        self.assertEqual(listener.open_read_only, [True])
        self.assertEqual(sender.writes, [bytes(hyperx_cloud3s.make_request(0x06))])
        self.assertEqual(listener.writes, [])

    def test_rapoo_vt3s_listens_passively_only_on_verified_report_07(self):
        row = metadata(0x24AE, 0x1411, 0xFF00, 2)
        valid = dict(row, rapoo_passive_vt_report_verified=True)
        device = FakeDevice(0, 19, [])
        frames = deque([bytes.fromhex("07 12 00 00 00 00 00 01 50") + bytes(10),
                        bytes.fromhex("07 10 00 00 00 00 00 03 5E") + bytes(10)])
        device.read = lambda *_: frames.popleft()
        with (patch.object(rapoo, "hid", SimpleNamespace(device=lambda: device)),
              patch.object(rapoo.hidlist, "enumerate", return_value=[row, valid]),
              patch.object(rapoo.time, "sleep")):
            status, = rapoo.RapooProvider().poll()
        self.assertEqual((status.level, status.charging), (94, True))
        self.assertEqual(device.opened, [b"control"])
        self.assertEqual(device.open_read_only, [True])
        self.assertEqual(device.writes, [])
        self.assertEqual(device.closed, 1)

    def test_rapoo_other_passive_models_open_read_only(self):
        for pid in (0x1417, 0x1464, 0x1466, 0x14A2, 0x1B01, 0x1B0C, 0x1B0D, 0x1B15, 0x1B20, 0x1B21):
            with self.subTest(pid=pid):
                row = dict(metadata(0x24AE, pid, 0xFF00, 2),
                           rapoo_passive_vt_report_verified=True)
                device = FakeDevice(0, 19, [])
                device.read = lambda *_: bytes.fromhex("07 10 00 00 00 00 00 01 5E") + bytes(10)
                with (patch.object(rapoo, "hid", SimpleNamespace(device=lambda: device)),
                      patch.object(rapoo.hidlist, "enumerate", return_value=[row])):
                    status, = rapoo.RapooProvider().poll()
                self.assertEqual((status.level, status.charging), (94, False))
                self.assertEqual(device.open_read_only, [True])
                self.assertEqual(device.writes, [])
                self.assertEqual(device.closed, 1)

    def test_rapoo_vt3s_does_not_fallback_to_write_access(self):
        class ReadDenied(FakeDevice):
            def open_path(self, path, *, read_only=False):
                super().open_path(path, read_only=read_only)
                if read_only:
                    raise OSError("read access denied")

        row = dict(metadata(0x24AE, 0x1411, 0xFF00, 2),
                   rapoo_passive_vt_report_verified=True)
        device = ReadDenied(0, 19, [])
        with (patch.object(rapoo, "hid", SimpleNamespace(device=lambda: device)),
              patch.object(rapoo.hidlist, "enumerate", return_value=[row])):
            self.assertEqual(rapoo.RapooProvider().poll(), [])
        self.assertEqual(device.open_read_only, [True])
        self.assertEqual(device.writes, [])
        self.assertEqual(device.reads, [])

    def test_atk_nano_only_reads_a_verified_report_08_collection(self):
        for page in (0xFF02, 0xFF04):
            with self.subTest(page=page):
                row = metadata(0x373B, 0x11FE, page, 2)
                row["atk_nano_report_verified"] = True
                adjacent = {**row, "product_id": 0x11D9, "path": b"adjacent"}
                unverified = {**row, "atk_nano_report_verified": False, "path": b"unverified"}
                device = FakeDevice(17, 17, [VGN_QUERY, VGN_REPLY])
                hid = SimpleNamespace(enumerate=lambda *_: [row, adjacent, unverified],
                                      device=lambda: device)
                with patch.object(mouse_receivers, "hid", hid):
                    result, = mouse_receivers.AtkNanoReceiverProvider().poll()
                    self.assertEqual((result.level, result.charging), (95, False))
                    self.assertEqual(device.opened, [b"control"])
                    self.assertEqual(device.writes, [VGN_QUERY])
                    hid.enumerate = lambda *_: [row, {**row, "path": b"duplicate"}]
                    self.assertEqual(mouse_receivers.AtkNanoReceiverProvider().poll(), [])
                    self.assertEqual(device.opened, [b"control"])

    def test_vgn_validates_reply_and_ignores_events_echo_bad_checksum(self):
        rows = [metadata(0x3554, 0xF503, 0xFF02, 0x0002),
                metadata(0x3554, 0xF505, 0xFF02, 0x0002, "adjacent-pid"),
                metadata(0x3554, 0xF503, 0xFF02, 0x0002, "wrong-interface", 2)]
        device = FakeDevice(17, 17, [b"\x08\x03" + bytes(15), VGN_QUERY,
                                    VGN_REPLY[:-1] + b"\xD4", VGN_REPLY])
        hid = SimpleNamespace(enumerate=lambda *_: rows, device=lambda: device)
        with patch.object(mouse_receivers, "hid", hid):
            result, = mouse_receivers.VgnF1MobaProvider().poll()
        self.assertEqual((result.level, result.charging), (95, False))
        self.assertEqual(device.opened, [b"control"])
        self.assertEqual(device.writes, [VGN_QUERY])
        self.assertTrue(all(read[0] == "interrupt" for read in device.reads))

    def test_rejects_multiple_candidates_and_incompatible_lengths_before_writing(self):
        for provider, vid, pid, page, usage, size in (
            (mouse_receivers.RapooVt9AirProvider, 0x24AE, 0x1200, 0xFF00, 0x000E, 32),
            (mouse_receivers.VgnF1MobaProvider, 0x3554, 0xF503, 0xFF02, 0x0002, 17),
        ):
            with self.subTest(provider=provider.name):
                row = metadata(vid, pid, page, usage)
                duplicate = metadata(vid, pid, page, usage, "second-control")
                device = FakeDevice(size + 1, size, [])
                hid = SimpleNamespace(enumerate=lambda *_: [row, duplicate], device=lambda: device)
                with patch.object(mouse_receivers, "hid", hid):
                    self.assertEqual(provider().poll(), [])
                    self.assertEqual(device.opened, [])
                    hid.enumerate = lambda *_: [{**row, "product_string": "普通接收器"}]
                    self.assertEqual(provider().poll(), [])
                    self.assertEqual(device.opened, [])
                    hid.enumerate = lambda *_: [row]
                    self.assertEqual(provider().poll(), [])
                self.assertEqual(device.opened, [b"control"])
                self.assertEqual(device.writes, [])
                self.assertEqual(device.closed, 1)

    def test_gateway_keeps_two_same_pid_physical_receivers_separate(self):
        first = Receiver(0x3554, 0xF503, r"USB\VID_3554&PID_F503\FIRST")
        second = Receiver(0x3554, 0xF503, r"USB\VID_3554&PID_F503\SECOND")
        nearby = Receiver(0x3554, 0xF502, r"USB\VID_3554&PID_F502\NEARBY")
        devices = {root.identity: FakeDevice(17, 17, [VGN_REPLY]) for root in (first, second, nearby)}
        windows = SimpleNamespace(
            paths_by_receiver=lambda receivers: {r.identity: (r.identity,) for r in receivers},
            parent_for=lambda path: path,
            metadata=lambda path, root: metadata(root.vid, root.pid, 0xFF02, 0x0002, path),
        )
        transport = SimpleNamespace(invoke=lambda action, _: action(),
                                    device=lambda: devices[gate.local.scope.root.identity])
        gate = Gateway(transport, windows)
        hid = ModuleType("hid")
        gate.install(hid)
        gate.update([first, second, nearby])
        with patch.object(mouse_receivers, "hid", hid):
            statuses = ScopedProvider(mouse_receivers.VgnF1MobaProvider, gate).poll()
        engine = Engine.__new__(Engine)
        engine.gate, engine.observed = gate, {}
        replies = engine.project(statuses, {status.key for status in statuses})
        self.assertEqual([r["usb_instance"] for r in replies], [first.instance, second.instance])
        self.assertEqual([r["level"] for r in replies], [95, 95])
        self.assertNotEqual(replies[0]["key"], replies[1]["key"])
        self.assertTrue(all(r["fresh"] for r in replies))
        self.assertEqual(devices[nearby.identity].opened, [])


if __name__ == "__main__":
    unittest.main()
