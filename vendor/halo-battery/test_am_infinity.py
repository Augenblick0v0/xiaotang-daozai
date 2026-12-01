"""怒喵和共用接收器 ID 的电量读法回归测试。"""

from pathlib import Path
import sys
import unittest
from unittest.mock import Mock, patch

sys.path.insert(0, str(Path(__file__).resolve().parent / "upstream"))
from providers import am_infinity


class AmInfinityTests(unittest.TestCase):
    def poll(self, product, reply, interface=2, pid=0x5007):
        control = {"product_id": pid, "product_string": product, "interface_number": interface,
                   "usage_page": 0xFFFF, "usage": 2, "path": b"control"}
        hid = Mock()
        device = hid.device.return_value
        device.send_feature_report.side_effect = len
        device.get_feature_report.return_value = reply
        with patch.object(am_infinity, "hid", hid), \
                patch.object(am_infinity.hidlist, "enumerate", return_value=[control]), \
                patch.object(am_infinity.time, "sleep"):
            readings = am_infinity.AmInfinityProvider().poll()
        return device, readings

    def test_infinity_100_reads_dongle_status_payload(self):
        # aminf-cli 的 .100 实机载荷，加上 Windows HID 传输的 0 号报告头。
        reply = bytes.fromhex("00 00 00 64 01 00 01 02 00 00 01 24") + bytes(53)
        device, readings = self.poll("AM INFINITY 8K MOUSE", reply)
        device.open_path.assert_called_once_with(b"control")
        device.send_feature_report.assert_called_once_with([0, 0xF7] + [0] * 63)
        device.get_feature_report.assert_called_once_with(0, 65)
        self.assertEqual([item.level for item in readings], [100])
        self.assertFalse(readings[0].charging_known)
        device.close.assert_called_once()

    def test_infinity_ignores_invalid_or_other_report_payloads(self):
        for reply in (b"", bytes(65), bytes([0, 0, 0, 101]) + bytes(61),
                      bytes([5, 0, 0, 80]) + bytes(61), bytes([0, 0, 0, 80])):
            with self.subTest(reply=reply[:4], length=len(reply)):
                _, readings = self.poll("AM INFINITY 8K MOUSE", reply)
                self.assertEqual(readings, [])

    def test_shared_receiver_keeps_ajazz_report(self):
        device, readings = self.poll("AJAZZ AJ159 APEX", bytes([5, 0, 0, 80]) + bytes(61))
        device.get_feature_report.assert_called_once_with(5, 65)
        self.assertEqual([item.level for item in readings], [80])
        self.assertFalse(readings[0].charging_known)

    def test_infinity_does_not_open_other_interface_or_cable(self):
        for interface, pid in ((1, 0x5007), (2, 0x402A)):
            device, readings = self.poll("AM INFINITY 8K MOUSE", b"", interface=interface, pid=pid)
            device.open_path.assert_not_called()
            self.assertEqual(readings, [])


if __name__ == "__main__":
    unittest.main()
