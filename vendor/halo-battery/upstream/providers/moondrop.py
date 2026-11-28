"""水月雨 GM01 Pro 的 2.4 GHz 接收器电量查询。"""

import time

import hid

from .base import DeviceStatus, Provider


VID, PID = 0x35D8, 0x0133
_REPORT_SIZE = 64
_QUERY = bytes((0x4B, 0x80, 0x27, 0x00)) + bytes(_REPORT_SIZE - 4)


def parse_battery(report):
    if (len(report) < 10 or bytes(report[:3]) != _QUERY[:3]
            or not 6 <= report[3] <= len(report) - 4
            or not report[8] or report[9] > 100):
        return None
    return report[9]


class MoondropProvider(Provider):
    name = "moondrop"

    def poll(self):
        # 实机电量报告位于消费者集合，同一接收器还包含音量键等其他集合。
        # https://github.com/wushuai0802/myfinder-device-battery/issues/127
        paths = [row["path"] for row in hid.enumerate(VID, PID)
                 if row.get("gm01_report_verified") is True]
        if len(paths) != 1:
            return []
        device = hid.device()
        try:
            device.open_path(paths[0])
            caps = device.get_report_lengths()
            if (caps["input"], caps["output"]) != (_REPORT_SIZE, _REPORT_SIZE):
                return []
            if device.write(_QUERY) != _REPORT_SIZE:
                return []
            deadline = time.monotonic() + 0.4
            while (remaining := int((deadline - time.monotonic()) * 1000)) > 0:
                report = device.read(_REPORT_SIZE, min(250, remaining))
                if (level := parse_battery(report)) is not None:
                    return [DeviceStatus("moondrop:gm01", "MOONDROP GM01 Pro", level,
                                         source=self.name, kind="headset", charging_known=False)]
        except OSError:
            return []
        finally:
            device.close()
        return []
