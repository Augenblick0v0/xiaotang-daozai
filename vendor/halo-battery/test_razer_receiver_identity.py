"""雷蛇设备的已识别类型应独立于电量回包。"""

import sys
import unittest
from types import ModuleType
from unittest.mock import patch

with patch.dict(sys.modules, {"hid": ModuleType("hid")}):
    from providers import razer


class RazerIdentityTests(unittest.TestCase):
    def poll(self, pid, reading=None):
        row = dict(product_id=pid, serial_number="receiver", path=b"fixture",
                   usage_page=0xFF14, usage=1)
        with patch.object(razer.hidlist, "enumerate", return_value=[row]), \
                patch.object(razer.RazerProvider, "_poll_group", return_value=reading), \
                patch.object(razer.RazerProvider, "_poll_v3", return_value=reading):
            return razer.RazerProvider().poll()

    def test_viper_reading_includes_mouse_type(self):
        mouse, = self.poll(0x00E6, (razer.STATUS_OK, 70, False))
        self.assertEqual((mouse.name, mouse.kind, mouse.level), ("Razer Viper V4 Pro", "mouse", 70))

    def test_identified_receivers_keep_their_type_without_battery(self):
        for pid, expected in [(0x00E6, "mouse"), (0x0577, "headset"), (0x025C, "keyboard")]:
            with self.subTest(pid=pid):
                identity, = self.poll(pid)
                self.assertEqual(identity.kind, expected)
                self.assertIsNone(identity.level)
                self.assertFalse(identity.charging_known)
                self.assertTrue(identity.ui_params["daozai_identity_confirmed"])
        self.assertEqual(self.poll(0x00B3), [])
