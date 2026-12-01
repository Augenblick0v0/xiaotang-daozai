"""验证报告 ID 准入只依赖零访问权限的 HID 元数据。"""

from types import SimpleNamespace
import unittest
from unittest.mock import Mock

from worker import WindowsHid
from win_hid import HIDP_STATUS_SUCCESS


class FakeHidMetadata:
    def __init__(self, *, vid=0x3837, pid=0x1018, page=0xFF01, usage=1,
                 input_length=64, output_length=64, feature_length=0, report_results=None):
        self.attributes = vid, pid
        self.caps = page, usage, input_length, output_length, feature_length
        self.report_results = report_results or {}
        self.report_calls = []
        self.preparsed = None

    def HidD_GetAttributes(self, handle, target):
        target._obj.vendor, target._obj.product = self.attributes
        return True

    def HidD_GetPreparsedData(self, handle, target):
        self.preparsed = 0x1234
        target._obj.value = self.preparsed
        return True

    def HidP_GetCaps(self, preparsed, target):
        self.require_preparsed(preparsed)
        caps = target._obj
        (caps.UsagePage, caps.Usage, caps.InputReportByteLength,
         caps.OutputReportByteLength, caps.FeatureReportByteLength) = self.caps
        return HIDP_STATUS_SUCCESS

    def HidD_FreePreparsedData(self, preparsed):
        self.require_preparsed(preparsed)
        self.preparsed = None

    def HidP_InitializeReportForID(self, kind, report_id, preparsed, buffer, length):
        self.require_preparsed(preparsed)
        assert bytes(buffer) == bytes(length)
        self.report_calls.append((kind, report_id, length))
        default = self.report_results.get(kind, (HIDP_STATUS_SUCCESS, report_id))
        status, initialized_id = self.report_results.get((kind, report_id), default)
        buffer[0] = bytes((initialized_id,))
        return status

    def require_preparsed(self, pointer):
        assert self.preparsed is not None and pointer.value == self.preparsed


class WinHidMcReportTest(unittest.TestCase):
    def metadata(self, dll, *, interface=2, product="MCHOSE A7 V3 Ultra+", same_parent=True):
        vid, pid = dll.attributes
        path = f"hid&mi_{interface:02x}#test"
        root = SimpleNamespace(vid=vid, pid=pid, identity=f"usb\\vid_{vid:04x}&pid_{pid:04x}\\test")
        handle = SimpleNamespace(handle=1, close=Mock())
        windows = WindowsHid.__new__(WindowsHid)
        windows._file = SimpleNamespace(open_path=Mock(return_value=handle))
        windows._metadata = SimpleNamespace(
            dll=dll, string=lambda _handle, kind: product if kind == "Product" else None,
        )
        windows.parent_for = lambda _path: root.identity if same_parent else None

        metadata = windows.metadata(path, root)
        if same_parent:
            windows._file.open_path.assert_called_once_with(path, access=0)
            handle.close.assert_called_once_with()
        else:
            windows._file.open_path.assert_not_called()
        self.assertIsNone(dll.preparsed)
        return metadata

    def test_verifies_input_and_output_on_the_same_preparsed_data(self):
        dll = FakeHidMetadata()
        metadata = self.metadata(dll)
        self.assertIs(metadata["mc_report_verified"], True)
        self.assertEqual(dll.report_calls, [(0, 0x4D, 64), (1, 0x4D, 64)])
        self.assertEqual(metadata["product_string"], "MCHOSE A7 V3 Ultra+")

    def test_verified_a7_pro_and_k5_share_the_same_descriptor_requirements(self):
        for product in ("MCHOSE A7 V3 Pro", "MCHOSE K5 Ultra"):
            with self.subTest(product=product):
                dll = FakeHidMetadata()
                self.assertIs(self.metadata(dll, product=product)["mc_report_verified"], True)
                self.assertEqual(dll.report_calls, [(0, 0x4D, 64), (1, 0x4D, 64)])

    def test_both_status_and_report_id_must_match(self):
        for report_type, result in (
            (0, (0xC011000A, 0x4D)),
            (1, (0xC011000A, 0x4D)),
            (0, (HIDP_STATUS_SUCCESS, 0)),
            (1, (HIDP_STATUS_SUCCESS, 0)),
        ):
            with self.subTest(report_type=report_type, result=result):
                dll = FakeHidMetadata(report_results={report_type: result})
                self.assertIs(self.metadata(dll)["mc_report_verified"], False)

    def test_other_models_interfaces_and_lengths_leave_report_unverified(self):
        for caps, metadata in (
            ({"pid": 0x100A}, {}),
            ({"vid": 0x5253}, {}),
            ({}, {"product": "MCHOSE A7 V3 Pro Max"}),
            ({}, {"product": "MCHOSE K7 V2 Ultra+"}),
            ({}, {"product": "MCHOSE A7 V3 Ultra+ unverified variant"}),
            ({}, {"interface": 1}),
            ({"page": 0xFF00}, {}),
            ({"usage": 2}, {}),
            ({"input_length": 65}, {}),
            ({"output_length": 63}, {}),
        ):
            with self.subTest(caps=caps, metadata=metadata):
                dll = FakeHidMetadata(**caps)
                self.assertIs(self.metadata(dll, **metadata)["mc_report_verified"], False)
                self.assertEqual(dll.report_calls, [])

    def test_gm01_only_proves_the_4b_report_on_a_matching_collection(self):
        dll = FakeHidMetadata(vid=0x35D8, pid=0x0133, page=0x000C, usage=1)
        self.assertIs(self.metadata(dll, interface=3)["gm01_report_verified"], True)
        self.assertEqual(dll.report_calls, [(0, 0x4B, 64), (1, 0x4B, 64)])

        for page, usage, caps, results in (
            (0x000C, 1, (3, 0), {}),
            (0x000B, 5, (64, 64), {}),
            (0xFF02, 2, (64, 64), {1: (0xC011000A, 0x02)}),
        ):
            with self.subTest(page=page, caps=caps):
                dll = FakeHidMetadata(vid=0x35D8, pid=0x0133, page=page, usage=usage,
                                      input_length=caps[0], output_length=caps[1],
                                      report_results=results)
                self.assertIs(self.metadata(dll)["gm01_report_verified"], False)

    def test_new_receivers_verify_the_exact_interface_and_both_report_ids(self):
        for vid, pid, interface, page, usage, size, input_id, output_id, proof in (
            (0x3554, 0xFB4F, 1, 0xFF02, 2, 17, 0x08, 0x08, "ipi_qi_pro_report_verified"),
            (0x391D, 0x1A01, 2, 0xFF01, 16, 65, 0, 0, "dragonfly_3_se_report_verified"),
            (0x37D7, 0x2501, 2, 0xFFA0, 1, 32, 0x04, 0x03, "flydigi_apex5_report_verified"),
            (0x0B05, 0x1AFA, 3, 0xFF00, 1, 64, 0xCC, 0xCC, "rog_delta_ii_report_verified"),
            (0x0B05, 0x193E, 1, 0xFF00, 1, 65, 0, 0, "rog_falchion_wireless_report_verified"),
        ):
            with self.subTest(proof=proof):
                dll = FakeHidMetadata(vid=vid, pid=pid, page=page, usage=usage,
                                      input_length=size, output_length=size)
                self.assertIs(self.metadata(dll, interface=interface - 1)[proof], False)
                self.assertEqual(dll.report_calls, [])
                self.assertIs(self.metadata(dll, interface=interface)[proof], True)
                self.assertEqual(dll.report_calls, [(0, input_id, size), (1, output_id, size)])
                dll.report_results[1] = HIDP_STATUS_SUCCESS, output_id ^ 1
                self.assertIs(self.metadata(dll, interface=interface)[proof], False)

    def test_passive_and_feature_report_directions_are_not_interchangeable(self):
        rapoo = FakeHidMetadata(vid=0x24AE, pid=0x1411, page=0xFF00, usage=2,
                               input_length=19, output_length=0)
        self.assertIs(self.metadata(rapoo)["rapoo_passive_vt_report_verified"], True)
        self.assertEqual(rapoo.report_calls, [(0, 7, 19)])

        vt9_mini = FakeHidMetadata(vid=0x24AE, pid=0x1861, page=0xFF00, usage=0x0E,
                                  input_length=32, output_length=0)
        self.assertIs(self.metadata(vt9_mini, interface=0)["rapoo_vt9_mini_report_verified"], False)
        self.assertIs(self.metadata(vt9_mini, interface=1)["rapoo_vt9_mini_report_verified"], True)
        self.assertEqual(vt9_mini.report_calls, [(0, 0xBB, 32)])
        s9 = FakeHidMetadata(vid=0x372E, pid=0x1026, page=0xFF06, usage=1, feature_length=64)
        self.assertIs(self.metadata(s9)["eweadn_s9_pro_report_verified"], True)
        self.assertEqual(s9.report_calls, [(2, 3, 64)])
        s9.report_results[2] = HIDP_STATUS_SUCCESS, 4
        self.assertIs(self.metadata(s9)["eweadn_s9_pro_report_verified"], False)

    def test_v98_requires_a_unique_numbered_report_on_the_control_collection(self):
        results = {1: (0xC011000A, 0), (1, 9): (HIDP_STATUS_SUCCESS, 9)}
        args = dict(vid=0x391D, pid=0x2A03, page=0xFF60, usage=0x61, report_results=results)
        self.assertEqual(self.metadata(FakeHidMetadata(**args))["vgn_v98_pro_v4_report_id"], 9)
        results[0] = 0xC011000A, 0
        self.assertIsNone(self.metadata(FakeHidMetadata(**args))["vgn_v98_pro_v4_report_id"])
        del results[0]
        results[1, 4] = HIDP_STATUS_SUCCESS, 4
        self.assertIsNone(self.metadata(FakeHidMetadata(**args))["vgn_v98_pro_v4_report_id"])
        self.assertIsNone(self.metadata(FakeHidMetadata(**{**args, "page": 0xFF61}))["vgn_v98_pro_v4_report_id"])

    def test_huafenda_device_info_requires_unnumbered_input_and_output(self):
        for vid, pid in ((0x0C45, 0xFEF9), (0x0C45, 0xFEFA), (0x05AC, 0x024F)):
            for length in (33, 65):
                with self.subTest(vid=vid, pid=pid, length=length):
                    dll = FakeHidMetadata(vid=vid, pid=pid, page=0xFF60, usage=0x61,
                                          input_length=length, output_length=length)
                    self.assertIs(self.metadata(dll)["huafenda_device_info_verified"], True)
                    dll.report_results[1] = HIDP_STATUS_SUCCESS, 1
                    self.assertIs(self.metadata(dll)["huafenda_device_info_verified"], False)

    def test_does_not_open_path_under_another_usb_receiver(self):
        dll = FakeHidMetadata()
        self.assertIsNone(self.metadata(dll, same_parent=False))
        self.assertEqual(dll.report_calls, [])


if __name__ == "__main__":
    unittest.main()
