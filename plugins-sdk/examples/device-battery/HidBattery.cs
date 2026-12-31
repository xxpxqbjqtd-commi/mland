// device-battery · Logitech HID++ 2.0 电量读取（仅标准库 / user32 / hid / setupapi；C# 5 兼容）
// 支持：Logitech LIGHTSPEED / Unifying / Bolt 接收器背后的 2.4G 设备，以及 USB 直连的 Logitech G 系列。
// 只做只读查询（ping / 读名称 / 读电量特征），不写设备配置、不改按键/灯效。
using System;
using System.Collections.Generic;
using System.Runtime.InteropServices;
using System.Text;
using System.Threading;

namespace MLandBattery
{
    public class DeviceBattery
    {
        public string Name;        // HID++ DEVICE_NAME 原始名
        public string ShortName;   // 适合列表展示的短名
        public string Connection;  // "2.4G" / "USB"
        public string Transport;   // "LIGHTSPEED 2.4G 接收器" / "USB 有线（HID++ 直连）"
        public int Percent;        // -1 = 未知
        public bool Approx;        // true = 由电压估算（约数）
        public string State;       // charging / full / almost_full / slow / discharging / critical / error / unknown
        public int VoltageMv;      // 0 = 无
        public string Source;      // 原始特征说明（诊断用）
    }

    public static class HidBattery
    {
        // ------------------------------------------------------------ Win32
        const int DIGCF_PRESENT = 0x02;
        const int DIGCF_DEVICEINTERFACE = 0x10;
        const uint GENERIC_READ = 0x80000000;
        const uint GENERIC_WRITE = 0x40000000;
        const uint FILE_SHARE_READ = 1;
        const uint FILE_SHARE_WRITE = 2;
        const uint OPEN_EXISTING = 3;
        const uint FILE_FLAG_OVERLAPPED = 0x40000000;
        const int ERROR_IO_PENDING = 997;
        const uint WAIT_OBJECT_0 = 0;

        [StructLayout(LayoutKind.Sequential)]
        struct SP_DEVICE_INTERFACE_DATA
        {
            public int cbSize;
            public Guid InterfaceClassGuid;
            public int Flags;
            public IntPtr Reserved;
        }

        [StructLayout(LayoutKind.Sequential)]
        struct HIDD_ATTRIBUTES
        {
            public int Size;
            public ushort VendorID;
            public ushort ProductID;
            public ushort VersionNumber;
        }

        [StructLayout(LayoutKind.Sequential)]
        struct HIDP_CAPS
        {
            public ushort Usage;
            public ushort UsagePage;
            public ushort InputReportByteLength;
            public ushort OutputReportByteLength;
            public ushort FeatureReportByteLength;
            [MarshalAs(UnmanagedType.ByValArray, SizeConst = 17)]
            public ushort[] Reserved;
            public ushort NumberLinkCollectionNodes;
            public ushort NumberInputButtonCaps;
            public ushort NumberInputValueCaps;
            public ushort NumberInputDataIndices;
            public ushort NumberOutputButtonCaps;
            public ushort NumberOutputValueCaps;
            public ushort NumberOutputDataIndices;
            public ushort NumberFeatureButtonCaps;
            public ushort NumberFeatureValueCaps;
            public ushort NumberFeatureDataIndices;
        }

        [StructLayout(LayoutKind.Sequential)]
        struct OVERLAPPED
        {
            public IntPtr Internal;
            public IntPtr InternalHigh;
            public uint Offset;
            public uint OffsetHigh;
            public IntPtr hEvent;
        }

        [DllImport("setupapi.dll", CharSet = CharSet.Unicode, SetLastError = true)]
        static extern IntPtr SetupDiGetClassDevsW(ref Guid classGuid, IntPtr enumerator, IntPtr hwndParent, uint flags);
        [DllImport("setupapi.dll", SetLastError = true)]
        static extern bool SetupDiEnumDeviceInterfaces(IntPtr hDevInfo, IntPtr devInfo, ref Guid interfaceClassGuid, uint memberIndex, ref SP_DEVICE_INTERFACE_DATA data);
        [DllImport("setupapi.dll", CharSet = CharSet.Unicode, SetLastError = true)]
        static extern bool SetupDiGetDeviceInterfaceDetailW(IntPtr hDevInfo, ref SP_DEVICE_INTERFACE_DATA data, IntPtr detailData, uint detailDataSize, out uint requiredSize, IntPtr devInfoData);
        [DllImport("setupapi.dll", SetLastError = true)]
        static extern bool SetupDiDestroyDeviceInfoList(IntPtr hDevInfo);
        [DllImport("hid.dll")]
        static extern void HidD_GetHidGuid(out Guid hidGuid);
        [DllImport("hid.dll", SetLastError = true)]
        static extern bool HidD_GetAttributes(IntPtr hidDeviceObject, ref HIDD_ATTRIBUTES attributes);
        [DllImport("hid.dll", SetLastError = true)]
        static extern bool HidD_GetPreparsedData(IntPtr hidDeviceObject, out IntPtr preparsedData);
        [DllImport("hid.dll")]
        static extern bool HidD_FreePreparsedData(IntPtr preparsedData);
        [DllImport("hid.dll")]
        static extern int HidP_GetCaps(IntPtr preparsedData, ref HIDP_CAPS capabilities);
        [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
        static extern IntPtr CreateFileW(string fileName, uint desiredAccess, uint shareMode, IntPtr securityAttributes, uint creationDisposition, uint flagsAndAttributes, IntPtr templateFile);
        [DllImport("kernel32.dll", SetLastError = true)]
        static extern bool CloseHandle(IntPtr handle);
        [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
        static extern IntPtr CreateEventW(IntPtr eventAttributes, bool manualReset, bool initialState, string name);
        [DllImport("kernel32.dll", SetLastError = true)]
        static extern bool ResetEvent(IntPtr handle);
        [DllImport("kernel32.dll", SetLastError = true)]
        static extern uint WaitForSingleObject(IntPtr handle, uint milliseconds);
        [DllImport("kernel32.dll", SetLastError = true)]
        static extern bool WriteFile(IntPtr handle, byte[] buffer, uint numberOfBytesToWrite, out uint numberOfBytesWritten, IntPtr overlapped);
        [DllImport("kernel32.dll", SetLastError = true)]
        static extern bool ReadFile(IntPtr handle, byte[] buffer, uint numberOfBytesToRead, out uint numberOfBytesRead, IntPtr overlapped);
        [DllImport("kernel32.dll", SetLastError = true)]
        static extern bool GetOverlappedResult(IntPtr handle, IntPtr overlapped, out uint numberOfBytesTransferred, bool wait);
        [DllImport("kernel32.dll", SetLastError = true)]
        static extern bool CancelIoEx(IntPtr handle, IntPtr overlapped);

        static readonly IntPtr INVALID_HANDLE_VALUE = new IntPtr(-1);

        // ------------------------------------------------------------ HID 流（overlapped + 可取消读）
        sealed class HidStream : IDisposable
        {
            IntPtr _h = INVALID_HANDLE_VALUE;
            IntPtr _ev = IntPtr.Zero;
            readonly int _inLen;
            readonly int _outLen;

            public HidStream(string path, int outLen, int inLen)
            {
                _inLen = Math.Max(1, inLen);
                _outLen = Math.Max(1, outLen);
                _h = CreateFileW(path, GENERIC_READ | GENERIC_WRITE, FILE_SHARE_READ | FILE_SHARE_WRITE, IntPtr.Zero, OPEN_EXISTING, FILE_FLAG_OVERLAPPED, IntPtr.Zero);
                if (_h == INVALID_HANDLE_VALUE) throw new InvalidOperationException("open failed err=" + Marshal.GetLastWin32Error());
                _ev = CreateEventW(IntPtr.Zero, true, false, null);
                if (_ev == IntPtr.Zero) { CloseHandle(_h); _h = INVALID_HANDLE_VALUE; throw new InvalidOperationException("event failed"); }
            }

            public void Dispose()
            {
                try { if (_ev != IntPtr.Zero) CloseHandle(_ev); } catch { }
                try { if (_h != INVALID_HANDLE_VALUE) CloseHandle(_h); } catch { }
                _ev = IntPtr.Zero; _h = INVALID_HANDLE_VALUE;
            }

            public int OutLenForWrite() { return _outLen; }

            int OvSize() { return Marshal.SizeOf(typeof(OVERLAPPED)); }

            IntPtr MakeOv()
            {
                IntPtr p = Marshal.AllocHGlobal(OvSize());
                OVERLAPPED ov = new OVERLAPPED();
                ov.hEvent = _ev;
                Marshal.StructureToPtr(ov, p, false);
                return p;
            }

            public bool Write(byte[] data)
            {
                if (data.Length != _outLen)
                {
                    byte[] padded = new byte[_outLen];
                    Array.Copy(data, padded, Math.Min(data.Length, _outLen));
                    data = padded;
                }
                ResetEvent(_ev);
                IntPtr ovp = MakeOv();
                try
                {
                    uint written;
                    bool ok = WriteFile(_h, data, (uint)data.Length, out written, ovp);
                    if (!ok)
                    {
                        int err = Marshal.GetLastWin32Error();
                        if (err != ERROR_IO_PENDING) return false;
                        if (WaitForSingleObject(_ev, 400) != WAIT_OBJECT_0)
                        {
                            CancelIoEx(_h, ovp);
                            GetOverlappedResult(_h, ovp, out written, true);
                            return false;
                        }
                        if (!GetOverlappedResult(_h, ovp, out written, false)) return false;
                    }
                    return true;
                }
                finally { Marshal.FreeHGlobal(ovp); }
            }

            public bool Read(byte[] buffer, int offset, int count, int timeoutMs)
            {
                if (timeoutMs < 1) timeoutMs = 1;
                ResetEvent(_ev);
                IntPtr ovp = MakeOv();
                try
                {
                    uint got;
                    bool ok = ReadFile(_h, buffer, (uint)buffer.Length, out got, ovp);
                    if (!ok)
                    {
                        int err = Marshal.GetLastWin32Error();
                        if (err != ERROR_IO_PENDING) return false;
                        if (WaitForSingleObject(_ev, (uint)timeoutMs) != WAIT_OBJECT_0)
                        {
                            CancelIoEx(_h, ovp);
                            GetOverlappedResult(_h, ovp, out got, true);
                            return false;
                        }
                        if (!GetOverlappedResult(_h, ovp, out got, false)) return false;
                    }
                    if (got > count) got = (uint)count;
                    if (offset > 0 && got > 0) Array.Copy(buffer, 0, buffer, offset, (int)got);
                    return got > 0;
                }
                finally { Marshal.FreeHGlobal(ovp); }
            }

            public void Drain(int firstMs)
            {
                byte[] buf = new byte[_inLen];
                int ms = firstMs;
                for (int i = 0; i < 12 && ms > 0; i++)
                {
                    if (!Read(buf, 0, buf.Length, ms)) break;
                    ms = 12;
                }
            }

            public bool ReadReport(out byte[] report, int timeoutMs)
            {
                byte[] buf = new byte[_inLen];
                if (!Read(buf, 0, buf.Length, timeoutMs)) { report = null; return false; }
                report = buf;
                return true;
            }
        }

        sealed class HidIface
        {
            public string Path;
            public int Pid;
            public int Usage;
            public int InLen;
            public int OutLen;
            public string Key; // 物理接口前缀（去掉 &colNN）
        }

        static List<HidIface> EnumerateVendorInterfaces()
        {
            List<HidIface> list = new List<HidIface>();
            Guid hidGuid;
            HidD_GetHidGuid(out hidGuid);
            Guid classGuid = hidGuid;
            IntPtr set = SetupDiGetClassDevsW(ref classGuid, IntPtr.Zero, IntPtr.Zero, DIGCF_PRESENT | DIGCF_DEVICEINTERFACE);
            if (set == INVALID_HANDLE_VALUE || set == IntPtr.Zero) return list;
            try
            {
                for (uint i = 0; i < 512; i++)
                {
                    SP_DEVICE_INTERFACE_DATA did = new SP_DEVICE_INTERFACE_DATA();
                    did.cbSize = Marshal.SizeOf(typeof(SP_DEVICE_INTERFACE_DATA));
                    if (!SetupDiEnumDeviceInterfaces(set, IntPtr.Zero, ref classGuid, i, ref did)) break;
                    uint req = 0;
                    SetupDiGetDeviceInterfaceDetailW(set, ref did, IntPtr.Zero, 0, out req, IntPtr.Zero);
                    if (req == 0 || req > 8192) continue;
                    IntPtr buf = Marshal.AllocHGlobal((int)req);
                    try
                    {
                        Marshal.WriteInt32(buf, IntPtr.Size == 8 ? 8 : 6);
                        uint dummy;
                        if (!SetupDiGetDeviceInterfaceDetailW(set, ref did, buf, req, out dummy, IntPtr.Zero)) continue;
                        string path = Marshal.PtrToStringUni(new IntPtr(buf.ToInt64() + 4));
                        if (string.IsNullOrEmpty(path)) continue;
                        string lower = path.ToLowerInvariant();
                        if (lower.IndexOf("vid_046d") < 0) continue;
                        if (lower.IndexOf("hid_device_system_vhf") >= 0) continue;
                        // 只关心 usage page 0xFF00 / usage 1(短) 或 2(长) 的 Logitech vendor HID++ 接口
                        IntPtr h = CreateFileW(path, 0, FILE_SHARE_READ | FILE_SHARE_WRITE, IntPtr.Zero, OPEN_EXISTING, 0, IntPtr.Zero);
                        if (h == INVALID_HANDLE_VALUE)
                        {
                            h = CreateFileW(path, GENERIC_READ | GENERIC_WRITE, FILE_SHARE_READ | FILE_SHARE_WRITE, IntPtr.Zero, OPEN_EXISTING, 0, IntPtr.Zero);
                        }
                        if (h == INVALID_HANDLE_VALUE) continue;
                        try
                        {
                            HIDD_ATTRIBUTES attrs = new HIDD_ATTRIBUTES();
                            attrs.Size = Marshal.SizeOf(typeof(HIDD_ATTRIBUTES));
                            if (!HidD_GetAttributes(h, ref attrs)) continue;
                            if (attrs.VendorID != 0x046D) continue;
                            IntPtr pp;
                            if (!HidD_GetPreparsedData(h, out pp)) continue;
                            HIDP_CAPS caps = new HIDP_CAPS();
                            try
                            {
                                if (HidP_GetCaps(pp, ref caps) < 0) continue;
                                if (caps.UsagePage != 0xFF00 || (caps.Usage != 1 && caps.Usage != 2)) continue;
                                HidIface hi = new HidIface();
                                hi.Path = path;
                                hi.Pid = attrs.ProductID;
                                hi.Usage = caps.Usage;
                                hi.InLen = caps.InputReportByteLength;
                                hi.OutLen = caps.OutputReportByteLength;
                                int col = lower.IndexOf("&col");
                                hi.Key = col > 0 ? lower.Substring(0, col) : lower;
                                list.Add(hi);
                            }
                            finally { HidD_FreePreparsedData(pp); }
                        }
                        finally { CloseHandle(h); }
                    }
                    finally { Marshal.FreeHGlobal(buf); }
                }
            }
            finally { SetupDiDestroyDeviceInfoList(set); }
            return list;
        }

        // ------------------------------------------------------------ HID++ 2.0
        const byte SW_ID = 0x0B;

        static byte[] BuildRequest(byte reportId, int dev, int feat, int funcHi, byte[] param, int totalLen)
        {
            byte[] raw = new byte[totalLen];
            raw[0] = reportId;
            raw[1] = (byte)(dev & 0xFF);
            raw[2] = (byte)(feat & 0xFF);
            raw[3] = (byte)((funcHi & 0xF0) | SW_ID);
            if (param != null) Array.Copy(param, 0, raw, 4, Math.Min(param.Length, totalLen - 4));
            return raw;
        }

        /// 发送一条 HID++ 2.0 长请求并等待匹配回复；返回 payload（不含 reportId/dev/feature/func），失败返回 null。
        static byte[] Request(HidStream hs, int dev, int feat, int funcHi, byte[] param, int timeoutMs)
        {
            byte fb = (byte)((funcHi & 0xF0) | SW_ID);
            hs.Drain(18);
            byte[] raw = BuildRequest(0x11, dev, feat, funcHi, param, hs.OutLenForWrite());
            if (!hs.Write(raw)) return null;
            DateTime deadline = DateTime.UtcNow.AddMilliseconds(timeoutMs);
            while (true)
            {
                int remain = (int)(deadline - DateTime.UtcNow).TotalMilliseconds;
                if (remain <= 0) return null;
                byte[] d;
                if (!hs.ReadReport(out d, remain)) return null;
                if (d.Length < 7) continue;
                if (d[0] != 0x11) continue;
                int rdev = d[1] & 0xFF;
                if (rdev != (dev & 0xFF) && rdev != ((dev & 0xFF) ^ 0xFF)) continue;
                if (d[2] == 0xFF)
                {
                    // 错误回复：[11, dev, FF, reqFeat, reqFunc, error]
                    if ((d[3] & 0xFF) == (feat & 0xFF) && d[4] == fb) return null;
                    continue;
                }
                if ((d[2] & 0xFF) == (feat & 0xFF) && d[3] == fb)
                {
                    byte[] payload = new byte[d.Length - 4];
                    Array.Copy(d, 4, payload, 0, payload.Length);
                    return payload;
                }
                // 其它回复/通知忽略
            }
        }

        static int Ping(HidStream hs, int dev, int timeoutMs)
        {
            byte mark = (byte)((Environment.TickCount + dev * 37) % 250 + 1);
            byte[] par = new byte[] { 0, 0, mark };
            byte[] p = Request(hs, dev, 0x00, 0x10, par, timeoutMs);
            if (p != null && p.Length >= 3 && p[2] == mark) return (p[0] << 8) | p[1];
            return -1;
        }

        /// 通过接收器 U1（短）接口触发 link notifications，拿到候选槽位（1..6）。
        static List<int> ReceiverCandidates(HidIface u1)
        {
            List<int> cands = new List<int>();
            if (u1 == null) return cands;
            try
            {
                using (HidStream hs = new HidStream(u1.Path, u1.OutLen, u1.InLen))
                {
                    hs.Drain(25);
                    // HID++ 1.0 write register 0x02 = 0x02（notify_devices，Solaar 同款扫描触发；只读发现用途）
                    byte[] cmd = new byte[u1.OutLen];
                    cmd[0] = 0x10; cmd[1] = 0xFF; cmd[2] = 0x80; cmd[3] = 0x02; cmd[4] = 0x02;
                    if (!hs.Write(cmd)) return cands;
                    DateTime deadline = DateTime.UtcNow.AddMilliseconds(420);
                    while (true)
                    {
                        int remain = (int)(deadline - DateTime.UtcNow).TotalMilliseconds;
                        if (remain <= 0) break;
                        byte[] d;
                        if (!hs.ReadReport(out d, remain)) break;
                        if (d.Length < 7 || d[0] != 0x10) continue;
                        int slot = d[1] & 0xFF;
                        if (d[2] == 0x41 && slot >= 1 && slot <= 6)
                        {
                            if (!cands.Contains(slot)) cands.Add(slot);
                        }
                        // ACK：10 ff 80 02 00 00 00 → 通知已发完
                        if (slot == 0xFF && d[2] == 0x80) break;
                    }
                }
            }
            catch { }
            cands.Sort();
            return cands;
        }

        /// 给多个槽位并行发 ping，收集在超时内回应的槽位。
        static List<int> PingSlots(HidStream hs, List<int> slots, int timeoutMs)
        {
            List<int> got = new List<int>();
            Dictionary<byte, int> marks = new Dictionary<byte, int>();
            int seed = (Environment.TickCount & 0xFF);
            foreach (int s in slots)
            {
                byte mark = (byte)(((seed + s * 53) % 230) + 10);
                while (marks.ContainsKey(mark)) mark = (byte)(mark + 1);
                marks[mark] = s;
                byte[] raw = BuildRequest(0x11, s, 0x00, 0x10, new byte[] { 0, 0, mark }, hs.OutLenForWrite());
                hs.Write(raw);
                Thread.Sleep(35);
            }
            DateTime deadline = DateTime.UtcNow.AddMilliseconds(timeoutMs);
            while (true)
            {
                int remain = (int)(deadline - DateTime.UtcNow).TotalMilliseconds;
                if (remain <= 0) break;
                byte[] d;
                if (!hs.ReadReport(out d, remain)) break;
                if (d.Length < 7 || d[0] != 0x11) continue;
                if (d[2] != 0x00 || d[3] != (byte)(0x10 | SW_ID)) continue;
                byte mark = d[6];
                int slot;
                if (marks.TryGetValue(mark, out slot))
                {
                    if (!got.Contains(slot)) got.Add(slot);
                    if (got.Count >= slots.Count) break;
                }
            }
            return got;
        }

        static int GetFeature(HidStream hs, int dev, int featureId, int timeoutMs)
        {
            byte[] p = Request(hs, dev, 0x00, 0x00, new byte[] { (byte)((featureId >> 8) & 0xFF), (byte)(featureId & 0xFF) }, timeoutMs);
            if (p == null || p.Length < 1) return 0;
            return p[0] & 0xFF;
        }

        static string ReadName(HidStream hs, int dev, int timeoutMs)
        {
            int idx = GetFeature(hs, dev, 0x0005, timeoutMs);
            if (idx == 0) return null;
            byte[] p = Request(hs, dev, idx, 0x00, null, timeoutMs);
            if (p == null || p.Length < 1) return null;
            int n = p[0] & 0xFF;
            if (n <= 0 || n > 120) return null;
            byte[] all = new byte[n];
            int off = 0;
            while (off < n)
            {
                byte[] chunk = Request(hs, dev, idx, 0x10, new byte[] { (byte)off }, timeoutMs);
                if (chunk == null || chunk.Length == 0) break;
                int take = Math.Min(n - off, chunk.Length);
                Array.Copy(chunk, 0, all, off, take);
                off += take;
            }
            if (off == 0) return null;
            try { return Encoding.UTF8.GetString(all, 0, off).Trim('\0', ' '); }
            catch { return null; }
        }

        static string ShortName(string name)
        {
            if (string.IsNullOrEmpty(name)) return "Logitech 设备";
            string s = name.Trim();
            string[] cuts = new string[] { " Wireless", " Gaming", " w/", " Keyboard", " Mouse" };
            int best = -1;
            foreach (string c in cuts)
            {
                int i = s.IndexOf(c, StringComparison.OrdinalIgnoreCase);
                if (i > 0 && (best < 0 || i < best)) best = i;
            }
            if (best > 0) s = s.Substring(0, best).Trim();
            if (s.Length > 40) s = s.Substring(0, 40).Trim();
            return s;
        }

        static int EstimatePercent(int mv)
        {
            int[,] table = new int[,] {
                {4186,100},{4067,90},{3989,80},{3922,70},{3859,60},{3811,50},{3778,40},
                {3751,30},{3717,20},{3671,10},{3646,5},{3579,2},{3500,0}
            };
            if (mv >= table[0, 0]) return table[0, 1];
            if (mv <= table[table.GetLength(0) - 1, 0]) return table[table.GetLength(0) - 1, 1];
            for (int i = 0; i < table.GetLength(0) - 1; i++)
            {
                int vh = table[i, 0], ph = table[i, 1], vl = table[i + 1, 0], pl = table[i + 1, 1];
                if (mv <= vh && mv >= vl)
                {
                    double pct = pl + (ph - pl) * (double)(mv - vl) / (double)(vh - vl);
                    return (int)Math.Round(pct);
                }
            }
            return 0;
        }

        static string UnifiedState(int status)
        {
            switch (status)
            {
                case 0x00: return "discharging";
                case 0x01: return "charging";
                case 0x02: return "almost_full";
                case 0x03: return "full";
                case 0x04: return "slow";
                case 0x05: return "error";
                case 0x06: return "error";
                default: return "unknown";
            }
        }

        static DeviceBattery QueryDevice(HidStream hs, int dev, string connection, string transport, int timeoutMs)
        {
            string name = ReadName(hs, dev, timeoutMs);
            DeviceBattery d = new DeviceBattery();
            d.Name = name ?? "";
            d.ShortName = ShortName(name);
            d.Connection = connection;
            d.Transport = transport;
            d.Percent = -1;
            d.State = "unknown";
            d.Source = "";

            // 1) UNIFIED_BATTERY 0x1004（标准百分比 + 状态）
            int idx = GetFeature(hs, dev, 0x1004, timeoutMs);
            if (idx > 0)
            {
                byte[] p = Request(hs, dev, idx, 0x10, null, timeoutMs);
                if (p != null && p.Length >= 3)
                {
                    int discharge = p[0] & 0xFF;
                    int level = p[1] & 0xFF;
                    int status = p[2] & 0xFF;
                    d.State = UnifiedState(status);
                    d.Source = "unified";
                    if (discharge > 0 && discharge <= 100) { d.Percent = discharge; d.Approx = false; }
                    else
                    {
                        int approx = level >= 8 ? 90 : level >= 4 ? 50 : level >= 2 ? 20 : level >= 1 ? 5 : 0;
                        d.Percent = approx; d.Approx = true;
                    }
                    if (d.Percent >= 0) return d;
                }
            }

            // 2) BATTERY_STATUS 0x1000（百分比 + 状态）
            idx = GetFeature(hs, dev, 0x1000, timeoutMs);
            if (idx > 0)
            {
                byte[] p = Request(hs, dev, idx, 0x00, null, timeoutMs);
                if (p != null && p.Length >= 3)
                {
                    int discharge = p[0] & 0xFF;
                    int status = p[2] & 0xFF;
                    if (discharge > 0 && discharge <= 100)
                    {
                        d.Percent = discharge; d.Approx = false;
                        d.State = UnifiedState(status);
                        d.Source = "status";
                        return d;
                    }
                }
            }

            // 3) BATTERY_VOLTAGE 0x1001（电压 → 估算百分比 + 充电状态位）
            idx = GetFeature(hs, dev, 0x1001, timeoutMs);
            if (idx > 0)
            {
                byte[] p = Request(hs, dev, idx, 0x00, null, timeoutMs);
                if (p != null && p.Length >= 3)
                {
                    int mv = ((p[0] & 0xFF) << 8) | (p[1] & 0xFF);
                    int flags = p[2] & 0xFF;
                    int chargeSts = flags & 0x03;
                    d.VoltageMv = mv;
                    d.Percent = EstimatePercent(mv);
                    d.Approx = true;
                    d.Source = "voltage";
                    if ((flags & 0x80) != 0)
                    {
                        d.State = chargeSts == 0x01 ? "full" : ((flags & 0x10) != 0 ? "slow" : "charging");
                    }
                    else if (chargeSts == 0x01) d.State = "full";
                    else if ((flags & 0x20) != 0) d.State = "critical";
                    else d.State = "discharging";
                    return d;
                }
            }

            // 4) ADC_MEASUREMENT 0x1F20（电压估算）
            idx = GetFeature(hs, dev, 0x1F20, timeoutMs);
            if (idx > 0)
            {
                byte[] p = Request(hs, dev, idx, 0x00, null, timeoutMs);
                if (p != null && p.Length >= 3)
                {
                    int mv = ((p[0] & 0xFF) << 8) | (p[1] & 0xFF);
                    int flags = p[2] & 0xFF;
                    if (mv > 1000)
                    {
                        d.VoltageMv = mv;
                        d.Percent = EstimatePercent(mv);
                        d.Approx = true;
                        d.Source = "adc";
                        if ((flags & 0x01) != 0) d.State = ((flags & 0x02) != 0) ? "charging" : "discharging";
                        return d;
                    }
                }
            }
            // HID++ 可通信但无电量特征：仍返回（让用户看到设备存在但无法读电量）
            d.Source = "none";
            if (name == null) return null;
            return d;
        }

        static string ReceiverTransport(int pid)
        {
            switch (pid)
            {
                case 0xC547:
                case 0xC539: return "LIGHTSPEED 2.4G 接收器";
                case 0xC52B:
                case 0xC532:
                case 0xC534:
                case 0xC537: return "Unifying 2.4G 接收器";
                case 0xC548: return "Bolt 2.4G 接收器";
                default: return "2.4G 接收器";
            }
        }

        static List<DeviceBattery> ScanOne(HidIface u2, HidIface u1, int pingTimeoutMs, int detailTimeoutMs)
        {
            List<DeviceBattery> list = new List<DeviceBattery>();
            try
            {
                using (HidStream hs = new HidStream(u2.Path, u2.OutLen, u2.InLen))
                {
                    hs.Drain(25);
                    // 直连设备（如 G703 有线）在 0xFF 上应答；接收器不会
                    int proto = Ping(hs, 0xFF, 480);
                    if (proto >= 0)
                    {
                        DeviceBattery d = QueryDevice(hs, 0xFF, "USB", "USB 有线（HID++ 直连）", detailTimeoutMs);
                        if (d != null) list.Add(d);
                        return list;
                    }
                    // 接收器：先通过 U1 通知获得候选槽位，再逐个 ping（休眠设备醒来可能 ~1.1s 才回；
                    // 逐个等待比批量并发更可靠——部分 LIGHTSPEED 接收器不会处理排队中的多条 ping）。
                    List<int> cands = ReceiverCandidates(u1);
                    List<int> active = new List<int>();
                    if (cands.Count > 0)
                    {
                        foreach (int slot in cands)
                        {
                            if (Ping(hs, slot, pingTimeoutMs) >= 0) active.Add(slot);
                        }
                    }
                    else
                    {
                        // 少数接收器不回 U1 通知：退回并行探测 1..6（单次等待，不逐个超时）
                        active = PingSlots(hs, new List<int>(new int[] { 1, 2, 3, 4, 5, 6 }), pingTimeoutMs);
                    }
                    foreach (int slot in active)
                    {
                        DeviceBattery d = QueryDevice(hs, slot, "2.4G", ReceiverTransport(u2.Pid), detailTimeoutMs);
                        if (d != null) list.Add(d);
                    }
                }
            }
            catch { }
            return list;
        }

        /// 扫描全部 Logitech HID++ 接口（每个物理接收器/直连设备一个线程并行）。
        public static List<DeviceBattery> Scan(int pingTimeoutMs, int detailTimeoutMs)
        {
            List<DeviceBattery> result = new List<DeviceBattery>();
            List<HidIface> all;
            try { all = EnumerateVendorInterfaces(); }
            catch { return result; }
            Dictionary<string, HidIface> u1 = new Dictionary<string, HidIface>();
            List<HidIface> u2 = new List<HidIface>();
            foreach (HidIface h in all)
            {
                if (h.Usage == 1) u1[h.Key] = h;
                else if (h.Usage == 2) u2.Add(h);
            }
            List<DeviceBattery>[] parts = new List<DeviceBattery>[u2.Count];
            Thread[] threads = new Thread[u2.Count];
            for (int i = 0; i < u2.Count; i++)
            {
                int n = i;
                HidIface u1i;
                u1.TryGetValue(u2[n].Key, out u1i);
                threads[n] = new Thread(delegate() { parts[n] = ScanOne(u2[n], u1i, pingTimeoutMs, detailTimeoutMs); });
                threads[n].IsBackground = true;
                threads[n].Start();
            }
            int joinEach = Math.Max(2500, pingTimeoutMs + detailTimeoutMs * 6);
            foreach (Thread t in threads) t.Join(joinEach);
            for (int i = 0; i < parts.Length; i++) if (parts[i] != null) result.AddRange(parts[i]);
            return result;
        }
    }
}
