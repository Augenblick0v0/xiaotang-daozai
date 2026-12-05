"""仅为已核实的 2.4 GHz 接收器列出 Windows HID 集合。"""

from __future__ import annotations

import ctypes
import re
from ctypes import wintypes

from halo.hid_transport import MetadataApi, _HIDP_CAPS
from halo.native_io import WindowsApi


USB_INSTANCE = re.compile(r"USB\\VID_([0-9A-F]{4})&PID_([0-9A-F]{4})\\[^\\\x00]+", re.IGNORECASE)
HID_PATH = re.compile(r"\\\\\?\\(hid)\#([^#\\]+)\#([^#\\]+)\#\{[0-9a-f-]{36}\}", re.IGNORECASE)
INTERFACE = re.compile(r"&mi_([0-9a-f]{2})(?:&|#)", re.IGNORECASE)
HIDP_STATUS_SUCCESS = 0x00110000
MCHOSE_MOUSE_1018_NAMES = {
    "mchose a7 v3 ultra+": "迈从 A7 V3 Ultra+",
    "mchose a7 v3 pro": "迈从 A7 V3 Pro",
    "mchose k5 ultra": "迈从 K5 Ultra",
}


def _report_verified(dll, preparsed, report_type, report_id, size):
    # 仅在描述符的预解析数据中初始化报告，不与设备交换报告。
    report = ctypes.create_string_buffer(size)
    return (dll.HidP_InitializeReportForID(report_type, report_id, preparsed, report, size)
            == HIDP_STATUS_SUCCESS and report[0] == bytes((report_id,)))


def _report_pair_verified(dll, preparsed, input_id, size, *, output_id=None):
    return (_report_verified(dll, preparsed, 0, input_id, size)
            and _report_verified(dll, preparsed, 1, input_id if output_id is None else output_id, size))


class _Attributes(ctypes.Structure):
    _fields_ = [
        ("size", wintypes.ULONG),
        ("vendor", wintypes.USHORT),
        ("product", wintypes.USHORT),
        ("release", wintypes.USHORT),
    ]


class WindowsHid:
    def __init__(self, list_paths):
        self.list_paths = list_paths
        self._file = WindowsApi()
        self._metadata = MetadataApi()
        attributes = self._metadata.dll.HidD_GetAttributes
        attributes.argtypes = [wintypes.HANDLE, ctypes.POINTER(_Attributes)]
        attributes.restype = ctypes.c_ubyte
        initialize = self._metadata.dll.HidP_InitializeReportForID
        initialize.argtypes = [ctypes.c_int, ctypes.c_ubyte, ctypes.c_void_p,
                               ctypes.POINTER(ctypes.c_char), wintypes.ULONG]
        initialize.restype = ctypes.c_int32
        self._cfg = ctypes.WinDLL("cfgmgr32")
        methods = {
            "CM_Locate_DevNodeW": [ctypes.POINTER(wintypes.ULONG), wintypes.LPCWSTR, wintypes.ULONG],
            "CM_Get_Parent": [ctypes.POINTER(wintypes.ULONG), wintypes.ULONG, wintypes.ULONG],
            "CM_Get_Device_IDW": [wintypes.ULONG, wintypes.LPWSTR, wintypes.ULONG, wintypes.ULONG],
        }
        for name, args in methods.items():
            method = getattr(self._cfg, name)
            method.argtypes, method.restype = args, wintypes.ULONG

    def parent_for(self, path):
        # Windows HID 的符号链接包含对应设备实例。再由 PnP 验证祖先，避免路径猜测。
        match = HID_PATH.fullmatch(path)
        if match is None:
            return None
        node = wintypes.ULONG()
        if self._cfg.CM_Locate_DevNodeW(ctypes.byref(node), "\\".join(match.groups()), 0) != 0:
            return None
        parent = wintypes.ULONG()
        name = ctypes.create_unicode_buffer(512)
        for _ in range(10):
            if self._cfg.CM_Get_Parent(ctypes.byref(parent), node.value, 0) != 0:
                return None
            if self._cfg.CM_Get_Device_IDW(parent.value, name, len(name), 0) != 0:
                return None
            if USB_INSTANCE.fullmatch(name.value):
                return name.value.casefold()
            node.value = parent.value
        return None

    def paths_by_receiver(self, receivers):
        by_instance = {root.identity: [] for root in receivers}
        if by_instance:
            for path in self.list_paths() or ():
                root = self.parent_for(path)
                if root in by_instance:
                    by_instance[root].append(path)
        return {root: tuple(sorted(paths)) for root, paths in by_instance.items() if paths}

    def metadata(self, path, receiver):
        if self.parent_for(path) != receiver.identity:
            return None
        try:
            # 零访问权限，仅查询 HID 描述符与标识符；报告由上游传输层收发。
            handle = self._file.open_path(path, access=0)
        except OSError:
            return None
        dll = self._metadata.dll
        try:
            attributes = _Attributes(ctypes.sizeof(_Attributes))
            if (not dll.HidD_GetAttributes(handle.handle, ctypes.byref(attributes))
                    or (attributes.vendor, attributes.product) != (receiver.vid, receiver.pid)):
                return None
            preparsed = ctypes.c_void_p()
            if not dll.HidD_GetPreparsedData(handle.handle, ctypes.byref(preparsed)):
                return None
            try:
                caps = _HIDP_CAPS()
                if dll.HidP_GetCaps(preparsed, ctypes.byref(caps)) != HIDP_STATUS_SUCCESS:
                    return None
                strings = {}
                for key, field in (
                    ("serial_number", "SerialNumber"),
                    ("manufacturer_string", "Manufacturer"),
                    ("product_string", "Product"),
                ):
                    try:
                        strings[key] = self._metadata.string(handle, field)
                    except OSError:
                        strings[key] = None
                match = INTERFACE.search(path)
                interface = int(match[1], 16) if match else -1
                # 只接纳分别验证过 0900 查询的鼠标，其他共用 1018 的设备另行处理。
                mc_report_verified = (
                    (attributes.vendor, attributes.product) == (0x3837, 0x1018)
                    and (strings["product_string"] or "").strip().casefold() in MCHOSE_MOUSE_1018_NAMES
                    and (interface, caps.UsagePage, caps.Usage) == (2, 0xFF01, 0x0001)
                    and (caps.InputReportByteLength, caps.OutputReportByteLength) == (64, 64)
                    and _report_pair_verified(dll, preparsed, 0x4D, 64)
                )
                gm01_report_verified = (
                    (attributes.vendor, attributes.product) == (0x35D8, 0x0133)
                    and (caps.UsagePage, caps.Usage) in ((0x000C, 0x0001), (0xFF02, 0x0002))
                    and (caps.InputReportByteLength, caps.OutputReportByteLength) == (64, 64)
                    and _report_pair_verified(dll, preparsed, 0x4B, 64)
                )
                vt9_air_report_verified = (
                    (attributes.vendor, attributes.product) == (0x24AE, 0x1200)
                    and (interface, caps.UsagePage, caps.Usage) == (1, 0xFF00, 0x000E)
                    and (caps.InputReportByteLength, caps.OutputReportByteLength) == (32, 32)
                    and _report_pair_verified(dll, preparsed, 0xBA, 32)
                )
                atk_nano_report_verified = (
                    (attributes.vendor, attributes.product) == (0x373B, 0x11FE)
                    and interface == 1 and (caps.UsagePage, caps.Usage) in ((0xFF02, 2), (0xFF04, 2))
                    and (caps.InputReportByteLength, caps.OutputReportByteLength) == (17, 17)
                    and _report_pair_verified(dll, preparsed, 0x08, 17)
                )
                vid_pid = attributes.vendor, attributes.product
                usage = caps.UsagePage, caps.Usage
                io_lengths = caps.InputReportByteLength, caps.OutputReportByteLength
                nuphy_wh80_verified = (
                    vid_pid == (0x19F5, 0x8F01) and interface == 1 and usage == (0x0001, 0x0000)
                    and io_lengths == (65, 65) and _report_pair_verified(dll, preparsed, 0, 65)
                )
                mchose_k7_1014_verified = (
                    vid_pid == (0x3837, 0x1014) and interface == 2 and usage == (0xFF01, 1)
                    and io_lengths == (64, 64) and _report_pair_verified(dll, preparsed, 0x4D, 64)
                )
                mchose_1015_keyboard_report_verified = (
                    vid_pid == (0x3837, 0x1015) and usage == (0xFF80, 1)
                    and io_lengths == (64, 64) and _report_pair_verified(dll, preparsed, 0x4D, 64)
                )
                sonix_keyboard_status_verified = (
                    vid_pid in ((0x0C45, 0xFEFE), (0x05AC, 0x024F)) and usage == (0xFF60, 0x61)
                    and io_lengths == (33, 33) and _report_pair_verified(dll, preparsed, 0, 33)
                )
                huafenda_device_info_verified = (
                    vid_pid in ((0x0C45, 0xFEF9), (0x0C45, 0xFEFA), (0x05AC, 0x024F))
                    and usage == (0xFF60, 0x61)
                    and io_lengths in ((33, 33), (65, 65))
                    and _report_pair_verified(dll, preparsed, 0, io_lengths[0])
                )
                vgn_turbo_plus_kc2_verified = (
                    vid_pid in ((0x391D, 0x1A21), (0x391D, 0x1A23)) and interface == 1 and usage == (0xFFC1, 1)
                    and io_lengths == (64, 64) and _report_pair_verified(dll, preparsed, 0xB4, 64, output_id=0xB3)
                )
                vgn_f2_turbo_plus_verified = (
                    vid_pid == (0x391D, 0x1A31) and interface == 1 and usage == (0xFF02, 2)
                    and "&col05#" in path.casefold()
                    and io_lengths == (17, 17) and _report_pair_verified(dll, preparsed, 8, 17)
                )
                ipi_qi_pro_report_verified = (
                    vid_pid == (0x3554, 0xFB4F) and interface == 1 and usage == (0xFF02, 0x0002)
                    and io_lengths == (17, 17) and _report_pair_verified(dll, preparsed, 0x08, 17)
                )
                dragonfly_3_se_report_verified = (
                    vid_pid == (0x391D, 0x1A01) and interface == 2 and usage == (0xFF01, 0x0010)
                    and io_lengths == (65, 65) and _report_pair_verified(dll, preparsed, 0, 65)
                )
                flydigi_apex5_report_verified = (
                    vid_pid == (0x37D7, 0x2501) and interface == 2 and usage == (0xFFA0, 0x0001)
                    and io_lengths == (32, 32) and _report_pair_verified(dll, preparsed, 0x04, 32, output_id=0x03)
                )
                rog_delta_ii_report_verified = (
                    vid_pid == (0x0B05, 0x1AFA) and interface == 3 and usage == (0xFF00, 0x0001)
                    and io_lengths == (64, 64) and _report_pair_verified(dll, preparsed, 0xCC, 64)
                )
                rog_falchion_wireless_report_verified = (
                    vid_pid == (0x0B05, 0x193E) and interface == 1 and usage[0] >= 0xFF00
                    and io_lengths == (65, 65) and _report_pair_verified(dll, preparsed, 0, 65)
                )
                in_len, out_len = io_lengths
                rapoo_passive_vt_report_verified = (
                    attributes.vendor == 0x24AE and attributes.product in (0x1411, 0x1417, 0x1466) and usage == (0xFF00, 2)
                    and 13 <= in_len <= 64 and _report_verified(dll, preparsed, 0, 7, in_len)
                )
                rapoo_vt9_mini_report_verified = (
                    vid_pid == (0x24AE, 0x1861) and interface == 1 and usage in ((0xFF00, 2), (0xFF00, 0x0E))
                    and 7 <= in_len <= 64 and _report_verified(dll, preparsed, 0, 0xBB, in_len)
                )
                feature_len = caps.FeatureReportByteLength
                rog_cetra_report_verified = (
                    vid_pid == (0x0B05, 0x1AD3) and usage == (0xFF00, 1)
                    and io_lengths == (64, 64) and _report_pair_verified(dll, preparsed, 0xCC, 64)
                )
                xiaomi_mouse_4_pro_report_verified = (
                    vid_pid == (0x2717, 0x50FC) and interface == 2 and usage == (0xFF03, 0)
                    and io_lengths == (33, 33) and _report_pair_verified(dll, preparsed, 0, 33)
                )
                xiaomi_gaming_mouse_2_report_verified = (
                    vid_pid == (0x2717, 0x5111) and usage == (0xFFEF, 0)
                    and feature_len == 64 and _report_verified(dll, preparsed, 2, 5, 64)
                )
                ajazz_ak820_max_plus_report_verified = (
                    vid_pid == (0x1A2C, 0x8FFF) and usage == (0xFF02, 2)
                    and ((in_len == 9 and _report_verified(dll, preparsed, 0, 0, 9))
                         or (in_len == 8 and _report_verified(dll, preparsed, 0, 0xAA, 8)))
                )
                eweadn_s9_pro_report_verified = (
                    vid_pid == (0x372E, 0x1026) and usage in ((0xFF00, 1), (0xFF06, 1))
                    and feature_len == 64 and _report_verified(dll, preparsed, 2, 3, 64)
                )
                atk_n9_v2_ultra_report_verified = (
                    vid_pid == (0x373B, 0x12D6) and usage == (0xFF90, 1)
                    and 22 <= in_len <= 64 and out_len == 64
                    and _report_verified(dll, preparsed, 0, 0x55, in_len)
                    and (_report_verified(dll, preparsed, 1, 0x55, 64)
                         # #1127 的固件把唯一的 64 字节输出标成 Constant。
                         or (caps.NumberOutputValueCaps == caps.NumberOutputButtonCaps == 0))
                )
                hyperx_stinger_core_report_verified = (
                    vid_pid == (0x03F0, 0x0A93) and usage == (0xFF00, 1)
                    and 32 <= feature_len <= 128 and _report_verified(dll, preparsed, 2, 0xFF, feature_len)
                )
                vgn_s99_report_verified = (
                    vid_pid == (0x320F, 0x5088) and usage == (0xFF1C, 0x0092)
                    and (strings["product_string"] or "").strip().casefold() == "vgn s99 2.4g dongle"
                    and io_lengths == (64, 64) and _report_pair_verified(dll, preparsed, 4, 64)
                )
                mchose_k7_ultra_report_verified = (
                    vid_pid == (0x3837, 0x1001) and usage == (0xFF01, 1)
                    and (strings["product_string"] or "").strip().casefold() == "mchose k7 ultra"
                    and feature_len in (21, 65) and _report_verified(dll, preparsed, 2, 0x11, feature_len)
                )
                inphic_in9_report_verified = (
                    vid_pid == (0x7768, 0x642C) and interface == 1 and usage == (0xFFB2, 1)
                    and in_len == 64 and _report_verified(dll, preparsed, 0, 6, 64)
                )
                aula_f87_pro_v2d_report_verified = (
                    vid_pid == (0x0C45, 0xFEFE) and interface == 3 and usage == (0xFF60, 0x0061)
                    and io_lengths == (33, 33) and _report_pair_verified(dll, preparsed, 0, 33)
                )
                hecate_g4m_pro_report_verified = (
                    vid_pid == (0x320F, 0x7063) and usage == (0xFF1C, 0x0092)
                    and io_lengths == (64, 64) and _report_pair_verified(dll, preparsed, 4, 64)
                )
                vgn_v87_pro_v2_report_id = None
                vgn_v98_pro_v4_report_id = None
                is_vgn_v87_v2 = (vid_pid == (0x391D, 0x2A06) and interface == 3
                                 and (strings["product_string"] or "").strip().casefold() == "vgn v87pro v2 2.4g dongle")
                is_vgn_v98_v4 = vid_pid[0] == 0x391D and vid_pid[1] in (0x2A03, 0x2A04, 0x2A0A)
                if usage == (0xFF60, 0x61) and io_lengths == (64, 64):
                    if is_vgn_v87_v2:
                        report_ids = [report_id for report_id in range(1, 256)
                                      if _report_pair_verified(dll, preparsed, report_id, 64)]
                        if len(report_ids) == 1:
                            vgn_v87_pro_v2_report_id = report_ids[0]
                    elif is_vgn_v98_v4:
                        report_ids = [report_id for report_id in range(1, 256)
                                      if _report_verified(dll, preparsed, 1, report_id, 64)]
                        if len(report_ids) == 1 and _report_verified(dll, preparsed, 0, report_ids[0], 64):
                            vgn_v98_pro_v4_report_id = report_ids[0]
                atk_nano_m_report_verified = (
                    vid_pid == (0x373B, 0x12E9) and usage in ((0xFF02, 2), (0xFF04, 2))
                    and io_lengths == (17, 17) and _report_pair_verified(dll, preparsed, 0x08, 17)
                )
                mchose_g98_report_verified = (
                    vid_pid == (0x41E4, 0x2004) and usage == (0xFF02, 2)
                    and io_lengths == (20, 20) and _report_pair_verified(dll, preparsed, 0x13, 20)
                )
            finally:
                dll.HidD_FreePreparsedData(preparsed)
            return {
                "path": path.encode("utf-8"),
                "vendor_id": receiver.vid,
                "product_id": receiver.pid,
                "release_number": attributes.release,
                "interface_number": interface,
                "usage_page": caps.UsagePage,
                "usage": caps.Usage,
                "bus_type": 1,
                "mc_report_verified": mc_report_verified,
                "mchose_g98_report_verified": mchose_g98_report_verified,
                "nuphy_wh80_verified": nuphy_wh80_verified,
                "mchose_k7_1014_verified": mchose_k7_1014_verified,
                "mchose_1015_keyboard_report_verified": mchose_1015_keyboard_report_verified,
                "sonix_keyboard_status_verified": sonix_keyboard_status_verified,
                "huafenda_device_info_verified": huafenda_device_info_verified,
                "vgn_turbo_plus_kc2_verified": vgn_turbo_plus_kc2_verified,
                "vgn_f2_turbo_plus_verified": vgn_f2_turbo_plus_verified,
                "gm01_report_verified": gm01_report_verified,
                "vt9_air_report_verified": vt9_air_report_verified,
                "atk_nano_report_verified": atk_nano_report_verified,
                "ipi_qi_pro_report_verified": ipi_qi_pro_report_verified,
                "dragonfly_3_se_report_verified": dragonfly_3_se_report_verified,
                "flydigi_apex5_report_verified": flydigi_apex5_report_verified,
                "rog_delta_ii_report_verified": rog_delta_ii_report_verified,
                "rog_falchion_wireless_report_verified": rog_falchion_wireless_report_verified,
                "rapoo_passive_vt_report_verified": rapoo_passive_vt_report_verified,
                "rapoo_vt9_mini_report_verified": rapoo_vt9_mini_report_verified,
                "rog_cetra_report_verified": rog_cetra_report_verified,
                "xiaomi_mouse_4_pro_report_verified": xiaomi_mouse_4_pro_report_verified,
                "xiaomi_gaming_mouse_2_report_verified": xiaomi_gaming_mouse_2_report_verified,
                "ajazz_ak820_max_plus_report_verified": ajazz_ak820_max_plus_report_verified,
                "eweadn_s9_pro_report_verified": eweadn_s9_pro_report_verified,
                "atk_n9_v2_ultra_report_verified": atk_n9_v2_ultra_report_verified,
                "atk_nano_m_report_verified": atk_nano_m_report_verified,
                "hyperx_stinger_core_report_verified": hyperx_stinger_core_report_verified,
                "vgn_s99_report_verified": vgn_s99_report_verified,
                "mchose_k7_ultra_report_verified": mchose_k7_ultra_report_verified,
                "inphic_in9_report_verified": inphic_in9_report_verified,
                "aula_f87_pro_v2d_report_verified": aula_f87_pro_v2d_report_verified,
                "hecate_g4m_pro_report_verified": hecate_g4m_pro_report_verified,
                "vgn_v87_pro_v2_report_id": vgn_v87_pro_v2_report_id,
                "vgn_v98_pro_v4_report_id": vgn_v98_pro_v4_report_id,
                **strings,
            }
        finally:
            handle.close()
