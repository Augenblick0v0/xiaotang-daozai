//! Windows PnP 与 BLE 分开读取；慢 GATT 请求不能阻塞连接状态和系统电量。
use super::{airpods,compat,device_kind,state::*};
use std::{sync::{Arc,atomic::{AtomicBool,Ordering},mpsc::{self,SyncSender}},time::{Duration,Instant}};
use windows::{core::{GUID,HSTRING,Interface,PCWSTR,RuntimeType},Foundation::{AsyncStatus,Collections::IIterable,IAsyncOperation,IPropertyValue},Devices::{Bluetooth::{BluetoothAddressType,BluetoothCacheMode,BluetoothConnectionStatus,BluetoothDevice,BluetoothLEDevice,GenericAttributeProfile::{GattCommunicationStatus,GattDeviceService}},Enumeration::DeviceInformation},Storage::Streams::DataReader};
use windows::Win32::{Devices::{DeviceAndDriverInstallation::*,Properties::*},Foundation::HWND,System::WinRT::{RoInitialize,RoUninitialize,RO_INIT_MULTITHREADED}};

mod airpods_monitor;

pub(super) struct Apartment;
impl Apartment {pub(super) fn new()->Option<Self>{unsafe {RoInitialize(RO_INIT_MULTITHREADED).ok()?;}Some(Self)}}
impl Drop for Apartment {fn drop(&mut self){unsafe {RoUninitialize();}}}

fn wait<T:RuntimeType+'static>(op:windows::core::Result<IAsyncOperation<T>>,stop:&AtomicBool)->Option<T> {
    wait_result(op, stop).ok()
}

fn wait_result<T: RuntimeType + 'static>(op: windows::core::Result<IAsyncOperation<T>>, stop: &AtomicBool)
    -> Result<T, windows::core::HRESULT>
{
    let op = op.map_err(|err| err.code())?;
    let start = Instant::now();
    loop {
        if stop.load(Ordering::Relaxed) || start.elapsed() > Duration::from_secs(3) {
            let _ = op.Cancel();
            return Err(windows::core::HRESULT::from_win32(995)); // ERROR_OPERATION_ABORTED
        }
        match op.Status().map_err(|err| err.code())? {
            AsyncStatus::Completed => return op.GetResults().map_err(|err| err.code()),
            AsyncStatus::Started => std::thread::sleep(Duration::from_millis(40)),
            _ => return Err(op.ErrorCode().unwrap_or_else(|err| err.code())),
        }
    }
}

// AEP 的 IsConnected 可能滞留在配对记录上。明确断开或设备不可用时丢弃该条，
// 访问被拒绝、超时等不确定情况仍沿用枚举结果，避免影响其他设备。
fn classic_connected(status: Result<BluetoothConnectionStatus, windows::core::HRESULT>) -> bool {
    match status {
        Ok(status) => status == BluetoothConnectionStatus::Connected,
        Err(code) => code != windows::core::HRESULT::from_win32(4319) // ERROR_DEVICE_NOT_AVAILABLE
            && code != windows::core::HRESULT::from_win32(1167), // ERROR_DEVICE_NOT_CONNECTED
    }
}

#[derive(Clone)]
struct PnpNode {address:String,container:Option<String>,battery:Option<u8>,airpods_model:Option<u16>}
struct DeviceSet(HDEVINFO);
impl Drop for DeviceSet {fn drop(&mut self){unsafe {let _=SetupDiDestroyDeviceInfoList(self.0);}}}

fn property(set:HDEVINFO,data:&SP_DEVINFO_DATA,key:&DEVPROPKEY)->Option<(DEVPROPTYPE,Vec<u8>)> {
    let mut kind=DEVPROPTYPE::default();let mut bytes=[0u8;512];let mut size=0;
    unsafe {SetupDiGetDevicePropertyW(set,data,key,&mut kind,Some(&mut bytes),Some(&mut size),0).ok()?;}
    Some((kind,bytes.get(..size as usize)?.to_vec()))
}
fn pnp_nodes()->Option<Vec<PnpNode>> {
    const BATTERY:DEVPROPKEY=DEVPROPKEY{fmtid:GUID::from_u128(0x104ea319_6ee2_4701_bd47_8ddbf425bbe5),pid:2};
    let set=DeviceSet(unsafe {SetupDiGetClassDevsW(None,PCWSTR::null(),HWND::default(),DIGCF_PRESENT|DIGCF_ALLCLASSES).ok()?});
    let mut nodes=vec![];
    for i in 0..u32::MAX {
        let mut data=SP_DEVINFO_DATA{cbSize:std::mem::size_of::<SP_DEVINFO_DATA>() as u32,..Default::default()};
        if unsafe {SetupDiEnumDeviceInfo(set.0,i,&mut data)}.is_err(){break;}
        let mut text=[0u16;512];let mut size=0;
        if unsafe {SetupDiGetDeviceInstanceIdW(set.0,&data,Some(&mut text),Some(&mut size))}.is_err(){continue;}
        let instance=String::from_utf16_lossy(&text[..(size as usize).saturating_sub(1).min(text.len())]);
        let Some(address)=pnp_address(&instance) else {continue};
        let root = instance.split('\\').nth(1).is_some_and(|s| s.to_ascii_uppercase().starts_with("DEV_"));
        let container=root.then(||property(set.0,&data,&DEVPKEY_Device_ContainerId)).flatten().and_then(|(ty,bytes)|{
            (ty==DEVPROP_TYPE_GUID&&bytes.len()==16&&bytes.iter().any(|b|*b!=0)).then(||bytes.iter().map(|b|format!("{b:02X}")).collect())
        });
        let battery=property(set.0,&data,&BATTERY).and_then(|(ty,bytes)|{
            (ty==DEVPROP_TYPE_BYTE&&bytes.len()==1).then(||bytes[0]).filter(|v|*v<=100)
        });
        nodes.push(PnpNode{address,container,battery,airpods_model:airpods_pnp_model(&instance)});
    }
    Some(nodes)
}

fn airpods_pnp_model(instance:&str)->Option<u16> {
    // 0001 表示蓝牙 SIG 厂商 ID，004C 是 Apple。只认远端经典蓝牙服务的型号。
    let upper=instance.to_ascii_uppercase();
    let hardware=upper.strip_prefix("BTHENUM\\{")?.split('\\').next()?;
    let (_,pid)=hardware.split_once("}_VID&0001004C_PID&")?;
    if pid.len()!=4 {return None;}
    u16::from_str_radix(pid,16).ok().filter(|id|airpods::supports_model(*id))
}

const BLUETOOTH_VENDOR:&str="System.DeviceInterface.Bluetooth.VendorId";
const BLUETOOTH_PRODUCT:&str="System.DeviceInterface.Bluetooth.ProductId";
const BLUETOOTH_MAJOR_CLASS:&str="System.Devices.Aep.Bluetooth.Cod.Major";
const BLUETOOTH_LE_CATEGORY:&str="System.Devices.Aep.Bluetooth.Le.Appearance.Category";

fn uint16_property(info:&DeviceInformation,name:&str)->Option<u16> {
    info.Properties().ok()?.Lookup(&HSTRING::from(name)).ok()?.cast::<IPropertyValue>().ok()?.GetUInt16().ok()
}

fn airpods_model(info:&DeviceInformation,address:Option<&str>,nodes:&[PnpNode])->Option<u16> {
    match uint16_property(info,BLUETOOTH_VENDOR) {
        Some(airpods::APPLE_COMPANY_ID) => {
            if let Some(model)=uint16_property(info,BLUETOOTH_PRODUCT).filter(|model|*model!=0) {
                return airpods::supports_model(model).then_some(model);
            }
        }
        Some(0)|None => {},
        Some(_) => return None,
    }
    let address=address?;
    let mut models=nodes.iter().filter(|n|n.address==address).filter_map(|n|n.airpods_model);
    let model=models.next()?;
    models.all(|other|other==model).then_some(model)
}

fn discover(previous:&[Endpoint],nodes:&[PnpNode],stop:&AtomicBool,enhanced:bool)->Option<Vec<Endpoint>> {
    let selectors=[(false,BluetoothDevice::GetDeviceSelectorFromConnectionStatus(BluetoothConnectionStatus::Connected).ok()?),
        (true,BluetoothLEDevice::GetDeviceSelectorFromConnectionStatus(BluetoothConnectionStatus::Connected).ok()?)];
    let mut found=vec![];
    for (ble,selector) in selectors {
        let category=if ble {BLUETOOTH_LE_CATEGORY} else {BLUETOOTH_MAJOR_CLASS};
        let mut properties=vec![HSTRING::from(category)];
        if enhanced {properties.extend([HSTRING::from(BLUETOOTH_VENDOR),HSTRING::from(BLUETOOTH_PRODUCT)]);}
        let properties=IIterable::<HSTRING>::try_from(properties).ok();
        let selector=HSTRING::from(format!("({selector}) AND System.Devices.Aep.IsConnected:=System.StructuredQueryType.Boolean#True"));
        // 任何一个传输枚举失败，都不把不完整快照当作设备断开。
        let infos=properties.as_ref().and_then(|properties| {
            wait(DeviceInformation::FindAllAsyncAqsFilterAndAdditionalProperties(&selector,properties),stop)
        }).or_else(||wait(DeviceInformation::FindAllAsyncAqsFilter(&selector),stop))?;
        for index in 0..infos.Size().ok()? {
            let Ok(info)=infos.GetAt(index) else {continue};
            let Ok(id)=info.Id() else {continue};
            let native_id=id.to_string();
            let cached=previous.iter().find(|endpoint|endpoint.id==native_id);
            let name=info.Name().ok().map(|s|s.to_string()).filter(|s|!s.trim().is_empty())
                .or_else(||cached.map(|endpoint|endpoint.name.clone()));
            let Some(name)=name else {continue};
            let paired=enhanced&&info.Pairing().and_then(|p|p.IsPaired()).unwrap_or(false);
            // 缓存只复用身份信息，不能代替本轮的经典蓝牙连接状态。
            let classic = if ble { None } else {
                match wait_result(BluetoothDevice::FromIdAsync(&id), stop) {
                    Ok(device) => {
                        let status = device.ConnectionStatus().map_err(|err| err.code());
                        let identity = (device.BluetoothAddress().ok(),
                            device.ClassOfDevice().ok().and_then(|v| v.RawValue().ok()));
                        let _ = device.Close();
                        if !classic_connected(status) { continue; }
                        Some(identity)
                    }
                    Err(code) if !classic_connected(Err(code)) => continue,
                    Err(_) => None,
                }
            };
            let (address,kind,address_type)=if let Some(old)=cached.filter(|endpoint|endpoint.address.is_some()&&(!ble||!paired||endpoint.paired_address_type.is_some())) {
                let kind=if old.kind==DeviceKind::Other {device_kind(&name,!ble,None)} else {old.kind};
                (old.address.clone(),kind,if ble {old.paired_address_type} else {Some(BluetoothAddressType::Public)})
            }else{
                let (address,class,address_type)=if ble {
                    if let Some(device)=wait(BluetoothLEDevice::FromIdAsync(&id),stop){
                        let result=(device.BluetoothAddress().ok(),device.Appearance().ok().and_then(|v|v.RawValue().ok()).map(u32::from),device.BluetoothAddressType().ok());let _=device.Close();result
                    }else{(None,None,None)}
                }else {
                    let (address, class) = classic.unwrap_or_default();
                    (address, class, Some(BluetoothAddressType::Public))
                };
                let address=address.and_then(|a|normalize_address(&format!("{a:012X}"))).or_else(||normalize_address(native_id.rsplit('-').next().unwrap_or_default()));
                (address,device_kind(&name,!ble,class),address_type)
            };
            let kind=if uint16_property(&info,category)==Some(if ble {1} else {2}) {DeviceKind::Phone} else {kind};
            let container=address.as_ref().and_then(|a|nodes.iter().find(|n|&n.address==a&&n.container.is_some())).and_then(|n|n.container.clone());
            let airpods_model=if paired {airpods_model(&info,address.as_deref(),nodes)} else {None};
            found.push(Endpoint{id:native_id,address,container,name,kind,ble,airpods_model,paired_address_type:address_type.filter(|_|paired)});
        }
    }
    Some(found)
}

struct BleHandle(BluetoothLEDevice);
impl Drop for BleHandle {fn drop(&mut self){let _=self.0.Close();}}
struct GattService(GattDeviceService);
impl Drop for GattService {fn drop(&mut self){let _=self.0.Close();}}

// 每个服务独立读取。可选特征的访问错误只影响该特征。
fn characteristic_value(service: &GattDeviceService, uuid: u128, stop: &AtomicBool) -> Option<Vec<u8>> {
    let chars = wait(service.GetCharacteristicsForUuidWithCacheModeAsync(GUID::from_u128(uuid),BluetoothCacheMode::Cached), stop)?;
    if chars.Status().ok()? != GattCommunicationStatus::Success { return None; }
    let characteristic = chars.Characteristics().ok()?.GetAt(0).ok()?;
    let result = wait(characteristic.ReadValueWithCacheModeAsync(BluetoothCacheMode::Uncached), stop)?;
    if result.Status().ok()? != GattCommunicationStatus::Success { return None; }
    let buffer = result.Value().ok()?;
    let length = buffer.Length().ok()? as usize;
    if !(1..=64).contains(&length) { return None; }
    let mut bytes = vec![0; length];
    DataReader::FromBuffer(&buffer).ok()?.ReadBytes(&mut bytes).ok()?;
    Some(bytes)
}

fn read_gatt(target:&Target,stop:&AtomicBool)->Option<Sample> {
    let device=BleHandle(wait(BluetoothLEDevice::FromIdAsync(&HSTRING::from(&target.endpoint.id)),stop)?);
    if device.0.ConnectionStatus().ok()?!=BluetoothConnectionStatus::Connected {return None;}
    let services=wait(device.0.GetGattServicesForUuidWithCacheModeAsync(GUID::from_u128(0x0000180f_0000_1000_8000_00805f9b34fb),BluetoothCacheMode::Cached),stop)?;
    if services.Status().ok()?!=GattCommunicationStatus::Success {return None;}
    let services:Vec<_>=services.Services().ok()?.into_iter().map(GattService).collect();
    const LEVEL: u128 = 0x00002a19_0000_1000_8000_00805f9b34fb;
    const STATUS: u128 = 0x00002bed_0000_1000_8000_00805f9b34fb;
    let (percent, charging) = services.iter().filter_map(|service| {
        let level = characteristic_value(&service.0, LEVEL, stop).and_then(|bytes| match bytes.as_slice() {
            [v] if *v <= 100 => Some(*v),
            _ => None,
        });
        let status = characteristic_value(&service.0, STATUS, stop)
            .and_then(|bytes| super::bas::parse_status(&bytes));
        super::bas::service_level(level, status)
    }).min_by_key(|(percent, _)| *percent)?;
    Some(Sample {
        key: target.key.clone(), session: target.session,
        reading: BatteryReading::new(percent,BatterySource::Gatt,Instant::now(),charging),
    })
}

#[derive(Default)]
struct PollSchedule { last:Option<Instant>, targets:Vec<(String,u64)> }
impl PollSchedule {
    fn due(&self,now:Instant)->bool {
        self.last.is_none_or(|at|now.saturating_duration_since(at)>=Duration::from_secs(60))
    }
    fn begin_read(&mut self,now:Instant,targets:Vec<(String,u64)>)->bool {
        if !self.due(now)&&targets==self.targets {return false;}
        self.last=Some(now);
        self.targets=targets;
        true
    }
}

fn windows_samples(targets:&[Target],nodes:&[PnpNode],now:Instant)->Vec<Sample> {
    let mut levels=std::collections::BTreeMap::new();
    for target in targets {
        let Some(address)=&target.endpoint.address else {continue};
        if let Some(level)=nodes.iter().filter(|n|&n.address==address).filter_map(|n|n.battery).min() {
            let value=levels.entry((&target.key,target.session)).or_insert(level);
            *value=level.min(*value);
        }
    }
    levels.into_iter().map(|((key,session),percent)|Sample{key:key.clone(),session,
        reading:BatteryReading::new(percent,BatterySource::Windows,now,None)}).collect()
}

pub(super) fn run(tx:SyncSender<Vec<super::Device>>,stop:Arc<AtomicBool>,store:compat::Store,airpods_active:Arc<AtomicBool>) {
    let Some(_apartment)=Apartment::new() else {return};
    let (jobs,requests)=mpsc::sync_channel::<Vec<Target>>(1);
    let (results,readings)=mpsc::sync_channel::<Sample>(128);
    let gatt_stop=stop.clone();
    let worker=std::thread::Builder::new().name("daozai-bluetooth-gatt".into()).spawn(move||{
        let Some(_apartment)=Apartment::new() else {return};
        while !gatt_stop.load(Ordering::Relaxed){
            let Ok(mut targets)=requests.recv_timeout(Duration::from_millis(200)) else {continue};
            while let Ok(latest)=requests.try_recv(){targets=latest;}
            for target in targets.iter().filter(|t|t.endpoint.ble){
                if gatt_stop.load(Ordering::Relaxed){return;}
                if let Some(reading)=read_gatt(target,&gatt_stop){let _=results.try_send(reading);}
            }
        }
    }).ok();
    let mut state=State::default();let mut nodes=vec![];let mut schedule=PollSchedule::default();
    let mut airpods=airpods_monitor::Monitor::default();
    let airpods_enabled=||airpods_active.load(Ordering::Relaxed)&&store.airpods_enabled();
    let mut published_airpods=false;
    while !stop.load(Ordering::Relaxed){
        let now=Instant::now();
        let due=schedule.due(now);
        let mut fresh_nodes=if due {pnp_nodes()}else{None};
        if let Some(found)=&fresh_nodes {nodes=found.clone();}
        let enhanced=airpods_enabled();
        if let Some(found)=discover(state.endpoints(),&nodes,&stop,enhanced){
            state.discover(found,now);let targets=state.targets();
            let ids:Vec<_>=targets.iter().map(|t|(t.endpoint.id.clone(),t.session)).collect();
            if schedule.begin_read(now,ids) {
                // 新连接需要重新查询，不能把上轮缓存重新打上当前时间。
                if !due {fresh_nodes=pnp_nodes();}
                if let Some(fresh)=fresh_nodes{
                    for sample in windows_samples(&targets,&fresh,Instant::now()) {state.ingest(sample);}
                    nodes=fresh;
                }
                let _=jobs.try_send(targets.clone());
            }
            while let Ok(reading)=readings.try_recv(){state.ingest(reading);}
            let now=Instant::now();
            let mut devices=state.devices(now);
            airpods.update(enhanced&&airpods_enabled(),&targets,&mut devices,&stop,now);
            let has_airpods=devices.iter().any(|device|device.airpods.is_some());
            match tx.try_send(devices) {
                Ok(())=>published_airpods=has_airpods,
                Err(mpsc::TrySendError::Disconnected(_))=>break,
                Err(mpsc::TrySendError::Full(_))=>{}
            }
        } else {
            let now=Instant::now();
            airpods.update(false,&[],&mut [],&stop,now);
            // 保留最近一次连接态，枚举失败时也要撤掉已经停止采集的增强读数。
            if published_airpods {
                match tx.try_send(state.devices(now)) {
                    Ok(())=>published_airpods=false,
                    Err(mpsc::TrySendError::Disconnected(_))=>break,
                    Err(mpsc::TrySendError::Full(_))=>{}
                }
            }
        }
        for _ in 0..20 {if stop.load(Ordering::Relaxed){break;}std::thread::sleep(Duration::from_millis(100));}
    }
    stop.store(true,Ordering::Relaxed);drop(jobs);if let Some(worker)=worker{let _=worker.join();}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stale_classic_selector_cannot_override_device_status() {
        use BluetoothConnectionStatus as Status;
        assert!(!classic_connected(Ok(Status::Disconnected)));
        assert!(!classic_connected(Err(windows::core::HRESULT::from_win32(4319))));
        assert!(classic_connected(Ok(Status::Connected)));
        // 权限受限时仍可用系统枚举结果，不误报断开。
        assert!(classic_connected(Err(windows::core::HRESULT::from_win32(5))));
    }

    #[test]
    fn bluetooth_poll_interval_and_reconnect() {
        let now=Instant::now();
        let ids=vec![("le".to_string(),1)];
        let mut schedule=PollSchedule::default();
        assert!(schedule.begin_read(now,ids.clone()));
        assert!(!schedule.begin_read(now+Duration::from_secs(59),ids.clone()));
        let next=now+Duration::from_secs(60);
        assert!(schedule.begin_read(next,ids));
        assert!(schedule.begin_read(next,vec![("le".into(),2)]));
        assert!(schedule.begin_read(next,vec![]));
    }

    #[test]
    fn bluetooth_poll_interval_advances_when_gatt_queue_is_full() {
        let now=Instant::now();
        let ids=vec![("le".to_string(),1)];
        let (jobs,_requests)=mpsc::sync_channel(1);
        jobs.try_send(()).unwrap();

        let mut schedule=PollSchedule::default();
        assert!(schedule.begin_read(now,ids.clone()));
        assert!(matches!(jobs.try_send(()),Err(mpsc::TrySendError::Full(()))));
        assert!(!schedule.begin_read(now+Duration::from_secs(2),ids.clone()));
        assert!(schedule.begin_read(now+Duration::from_secs(60),ids));
    }

    #[test]
    fn bluetooth_windows_nodes_merge_before_gatt_fallback() {
        let now=Instant::now();
        let mut state=State::default();
        let ep=|id:&str,addr:&str|Endpoint{id:id.into(),name:id.into(),address:Some(addr.into()),
            kind:DeviceKind::Other,container:Some("group".into()),ble:true,airpods_model:None,paired_address_type:None};
        state.discover(vec![ep("a","001122334455"),ep("b","001122334456")],now);
        let targets=state.targets();
        let node=|addr:&str,battery|PnpNode{address:addr.into(),battery,container:None,airpods_model:None};
        let nodes=[node("001122334455",None),node("001122334456",Some(32)),node("001122334455",Some(70)),node("001122334457",Some(1))];
        let mut samples=windows_samples(&targets,&nodes,now);
        assert_eq!(samples.len(),1);
        let mut sample=samples.pop().unwrap();assert_eq!(sample.reading.percent,32);
        state.ingest(sample.clone());
        sample.reading=BatteryReading::new(35,BatterySource::Gatt,now,Some(true));
        state.ingest(sample);
        assert_eq!(state.devices(now)[0].battery,Some(35));
        let later=now+FRESH_FOR+Duration::from_secs(1);
        for s in windows_samples(&targets,&[node("001122334455",Some(30))],later) {state.ingest(s);}
        assert_eq!(state.devices(later)[0].battery,Some(30));
    }

    #[test]
    fn airpods_model_from_pnp_requires_apple_bluetooth_vendor() {
        let suffix=r"\7&331D6FF8&0&AABBCCDDEE01_C00000000";
        let instance=|vendor,product|format!("BTHENUM\\{{0000110E-0000-1000-8000-00805F9B34FB}}_VID&{vendor}_PID&{product}{suffix}");
        assert_eq!(airpods_pnp_model(&instance("0001004c","2024")),Some(0x2024));
        assert_eq!(airpods_pnp_model(&instance("0002004C","2024")),None);
        assert_eq!(airpods_pnp_model(&instance("0001000A","2024")),None);
        assert_eq!(airpods_pnp_model(&instance("0001004C","FFFF")),None);
    }

    #[test]
    #[ignore="按需读取本机已连接设备，等待两个来源返回"]
    fn bluetooth_live_sources(){
        let service=crate::bt::spawn(compat::Store::default());let start=std::time::Instant::now();let mut snapshots=0;
        while start.elapsed()<std::time::Duration::from_secs(20){
            if let Ok(devices)=service.rx.recv_timeout(std::time::Duration::from_secs(1)){
                snapshots+=1;
                if snapshots==1||start.elapsed().as_secs()>=18 {
                    for device in &devices {println!("{} | connected={} | battery={:?} | source={:?} | charging={:?}",device.name,device.connected,device.battery,device.reading.as_ref().map(|r|r.source),device.reading.as_ref().and_then(|r|r.charging));}
                    println!("snapshot devices={}",devices.len());
                }
            }
        }
        assert!(snapshots>0,"Windows 设备枚举应返回完整快照");
    }
}
