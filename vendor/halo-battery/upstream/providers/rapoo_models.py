"""雷柏输入报告 0x07 适用的接收器。"""

RAPOO_VID = 0x24AE

# A HUB 的 07 号通知，同一布局已在 VT3S 的 FF00:0002 上实测。
# https://github.com/wushuai0802/myfinder-device-battery/issues/120
PASSIVE_VT = {
    0x1411: "雷柏 VT3S",
    0x1412: "雷柏 VT3",
    0x1417: "雷柏 VT3 MAX",
    0x1421: "雷柏 VT3S Max",
    0x1452: "雷柏 VT6 Max",
    # 官方 AHUB 的 VT_nrf54L 和 LM20RT 驱动均在 FF00:0002 处理 07 号输入。
    # https://hwsoft.rapoo.com/webdriver/AHUB_WEB/dist/assets/js/index-ChFGWQoH.js
    0x1464: "雷柏 VT3S V2",
    0x1466: "雷柏 VT9 V2",
    0x14A2: "雷柏 VT3S Air MAX",
    0x1B01: "雷柏 VT9S MAX V2",
    0x1B02: "雷柏 VT7S MAX V2",
    0x1B03: "雷柏 VT4 MAX V2",
    0x1B04: "雷柏 VT2S MAX V2",
    0x1B05: "雷柏 VT7 MAX V2",
    0x1B06: "雷柏 VT3 MAX V2",
    0x1B07: "雷柏 VT3S MAX V2",
    0x1B08: "雷柏 VT9 MAX V2",
    0x1B09: "雷柏 VT2 MAX V2",
    0x1B0A: "雷柏 VT1S MAX V2",
    0x1B0B: "雷柏 VT8 MAX V2",
    0x1B0C: "雷柏 VT3 Air MAX V2",
    0x1B0D: "雷柏 VT3S Air MAX V2",
    0x1B0E: "雷柏 VT7 Air MAX V2",
    0x1B0F: "雷柏 VT7S Air MAX V2",
    0x1B10: "雷柏 VT9 Air MAX V2",
    0x1B11: "雷柏 VT9S Air MAX V2",
    0x1B12: "雷柏 VT2 Air MAX V2",
    0x1B13: "雷柏 VT2S Air MAX V2",
    0x1B14: "雷柏 VT4 Air MAX V2",
    0x1B15: "雷柏 VT8 Air MAX V2",
    0x1B20: "雷柏 VT2 RT V2",
    0x1B21: "雷柏 VT2 RT MASTER V2",
}
