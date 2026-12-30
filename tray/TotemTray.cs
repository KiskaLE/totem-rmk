// Shows the battery of both halves of the keyboard in the notification area of Windows.
// Works over Bluetooth, over a USB cable and with the USB dongle.
//
// `build.cmd` compiles it with the compiler that is a part of Windows (C# 5).

using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.Drawing;
using System.IO;
using System.Linq;
using System.Reflection;
using System.Runtime.InteropServices;
using System.Text.RegularExpressions;
using System.Threading;
using System.Threading.Tasks;
using System.Windows.Forms;
using Microsoft.Win32;
using Microsoft.Win32.SafeHandles;

[assembly: AssemblyTitle("Totem Battery")]
[assembly: AssemblyProduct("Totem Battery")]
// The installer has the same version.
[assembly: AssemblyVersion("1.4.0")]

namespace TotemTray
{
    static class Program
    {
        [STAThread]
        static void Main(string[] arguments)
        {
            bool isFirst;
            using (var quit = new EventWaitHandle(false, EventResetMode.AutoReset, "TotemTray.Quit"))
            using (new Mutex(true, "TotemTray", out isFirst))
            {
                // The installer uses the arguments, see build-msi.ps1.
                if (arguments.Contains("/quit"))
                {
                    QuitRunning(quit);
                }
                else if (arguments.Contains("/uninstall"))
                {
                    QuitRunning(quit);
                    // This is only a temporary copy, the argument tells where the installed program is.
                    string program = arguments.Last();
                    if (Tray.IsStartedWithWindows(program))
                    {
                        Tray.ToggleAutostart(program);
                    }
                }
                else if (isFirst)
                {
                    // Otherwise the icon is blurry on displays with scaling.
                    SetProcessDPIAware();
                    SynchronizationContext.SetSynchronizationContext(new WindowsFormsSynchronizationContext());
                    Application.Run(new Tray(quit));
                }
            }
        }

        /// <summary>Windows can't replace or remove a program that is running.</summary>
        static void QuitRunning(EventWaitHandle quit)
        {
            Process self = Process.GetCurrentProcess();
            foreach (Process process in Process.GetProcessesByName("totem-tray"))
            {
                if (process.Id != self.Id && process.SessionId == self.SessionId)
                {
                    quit.Set();
                    if (!process.WaitForExit(5000))
                    {
                        process.Kill();
                    }
                }
            }
        }

        [DllImport("user32.dll")]
        static extern bool SetProcessDPIAware();
    }

    class Tray : ApplicationContext
    {
        const string RunKey = @"Software\Microsoft\Windows\CurrentVersion\Run";
        const string ThemeKey = @"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize";
        const string Name = "TotemTray";

        readonly Reader reader = new Reader();
        readonly NotifyIcon icon = new NotifyIcon();
        readonly System.Windows.Forms.Timer timer = new System.Windows.Forms.Timer();
        readonly MenuItem status = new MenuItem { Enabled = false };
        readonly MenuItem autostart = new MenuItem("Start with Windows");
        const string Settings = @"HKEY_CURRENT_USER\Software\TotemTray";
        readonly LowBatteryAlert alert = new LowBatteryAlert();
        readonly MenuItem log = new MenuItem("Log battery to CSV");
        readonly MenuItem voltage = new MenuItem("Show voltage");
        readonly MenuItem remaining = new MenuItem("Show estimated time left");
        readonly Discharge[] trends = { new Discharge(), new Discharge() };
        static readonly string[] TrendKeys = { "LeftDischarge", "RightDischarge" };
        Battery latest;
        readonly BatteryLog history = new BatteryLog();
        string shown;

        public Tray(WaitHandle quit)
        {
            autostart.Click += delegate { ToggleAutostart(Application.ExecutablePath); };
            var exit = new MenuItem("Exit", delegate { ExitThread(); });
            log.Click += delegate { log.Checked = !log.Checked; };
            voltage.Checked = Equals(Registry.GetValue(Settings, "ShowVoltage", 0), 1);
            voltage.Click += delegate {
                voltage.Checked = !voltage.Checked;
                Registry.SetValue(Settings, "ShowVoltage", voltage.Checked ? 1 : 0);
                UpdateText();
            };
            remaining.Checked = Equals(Registry.GetValue(Settings, "ShowTimeLeft", 0), 1);
            if (remaining.Checked)
                for (int i = 0; i < trends.Length; i++)
                    trends[i].Restore(Registry.GetValue(Settings, TrendKeys[i], null) as string[]);
            remaining.Click += delegate {
                remaining.Checked = !remaining.Checked;
                Registry.SetValue(Settings, "ShowTimeLeft", remaining.Checked ? 1 : 0);
                if (!remaining.Checked)
                {
                    using (var key = Registry.CurrentUser.CreateSubKey(@"Software\TotemTray"))
                        for (int i = 0; i < trends.Length; i++)
                        {
                            trends[i] = new Discharge();
                            key.DeleteValue(TrendKeys[i], false);
                        }
                }
                UpdateText();
            };
            icon.ContextMenu = new ContextMenu(new[] { status, new MenuItem("-"), voltage, remaining, AlertMenu(), log, autostart, exit });
            icon.ContextMenu.Popup += delegate { autostart.Checked = IsStartedWithWindows(Application.ExecutablePath); };

            timer.Tick += delegate { Update(); };
            timer.Interval = 5000;
            Update();
            ExitAfter(quit);
        }

        MenuItem AlertMenu()
        {
            var menu = new MenuItem("Low battery alert");
            int[] levels = { 0, 5, 10, 15, 20, 25, 30, 40, 50 };
            int saved = Registry.GetValue(Settings, "AlertPercent", null) as int? ?? 20;
            alert.Threshold = levels.Contains(saved) ? saved : 20;
            foreach (int level in levels)
            {
                var item = new MenuItem(level == 0 ? "Off" : level + "%") { RadioCheck = true };
                menu.Popup += delegate { item.Checked = alert.Threshold == level; };
                item.Click += delegate {
                    if (level == alert.Threshold) return;
                    Registry.SetValue(Settings, "AlertPercent", level);
                    alert.Threshold = level;
                    shown = null;
                };
                menu.MenuItems.Add(item);
            }
            return menu;
        }

        async void ExitAfter(WaitHandle quit)
        {
            await Task.Run(() => quit.WaitOne());
            ExitThread();
        }

        protected override void ExitThreadCore()
        {
            icon.Visible = false;
            base.ExitThreadCore();
        }

        async void Update()
        {
            timer.Stop();
            // The answer over Bluetooth takes a while.
            Show(await Task.Run(() => reader.Read()));
            timer.Start();
        }

        void UpdateText()
        {
            string[] estimates = null;
            if (remaining.Checked && latest != null)
            {
                estimates = new string[2];
                DateTime now = DateTime.UtcNow;
                for (int i = 0; i < trends.Length; i++)
                {
                    var trend = trends[i];
                    if (trend.Observe(latest, i, now))
                        Registry.SetValue(Settings, TrendKeys[i], trend.Save(), RegistryValueKind.MultiString);
                    estimates[i] = trend.Estimate(latest, i, now);
                }
            }
            string detail = latest == null ? "not connected" : latest.ToString(voltage.Checked, estimates);
            string text = "Totem: " + detail;
            // WinForms limits NotifyIcon.Text to 63 characters. Keep both halves.
            icon.Text = text.Length <= 63 ? text : detail;
            status.Text = text.Replace('\n', ' ');
        }

        void Show(Battery battery)
        {
            if (log.Checked && battery != null)
            {
                try { history.Append(battery); }
                catch (Exception ex)
                {
                    if (!(ex is IOException || ex is UnauthorizedAccessException)) throw;
                    log.Checked = false;
                    icon.ShowBalloonTip(10000, "Totem: CSV logging stopped", ex.Message, ToolTipIcon.Warning);
                }
            }
            latest = battery;
            UpdateText();
            int size = SystemInformation.SmallIconSize.Width;
            bool isLight = Equals(Registry.GetValue(@"HKEY_CURRENT_USER\" + ThemeKey, "SystemUsesLightTheme", 0), 1);

            string wanted = status.Text + size + isLight;
            if (wanted == shown)
            {
                return;
            }
            shown = wanted;

            Icon previous = icon.Icon;
            int? left = battery == null ? null : battery.Left;
            int? right = battery == null ? null : battery.Right;
            using (Bitmap bitmap = BatteryIcon.Draw(size, isLight ? Color.Black : Color.White, battery ?? Battery.NoData))
            {
                icon.Icon = Icon.FromHandle(bitmap.GetHicon());
            }
            icon.Visible = true;
            if (previous != null)
            {
                DestroyIcon(previous.Handle);
            }
            if (alert.Check(left, right))
                icon.ShowBalloonTip(10000, "Totem: Low battery", battery.ToString(voltage.Checked), ToolTipIcon.Warning);
        }

        static string Command(string program)
        {
            return "\"" + program + "\"";
        }

        public static bool IsStartedWithWindows(string program)
        {
            var command = Registry.GetValue(@"HKEY_CURRENT_USER\" + RunKey, Name, null) as string;
            return string.Equals(command, Command(program), StringComparison.OrdinalIgnoreCase);
        }

        public static void ToggleAutostart(string program)
        {
            using (RegistryKey key = Registry.CurrentUser.CreateSubKey(RunKey))
            {
                if (IsStartedWithWindows(program))
                {
                    key.DeleteValue(Name);
                }
                else
                {
                    key.SetValue(Name, Command(program));
                }
            }
        }

        [DllImport("user32.dll")]
        static extern bool DestroyIcon(IntPtr icon);
    }

    sealed class LowBatteryAlert
    {
        int threshold;
        bool leftLow, rightLow;

        public int Threshold
        {
            get { return threshold; }
            set { threshold = value; leftLow = rightLow = false; }
        }

        public bool Check(int? left, int? right)
        {
            // Always update both halves, even when both cross the threshold together.
            return CheckHalf(left, ref leftLow) | CheckHalf(right, ref rightLow);
        }

        bool CheckHalf(int? level, ref bool low)
        {
            if (threshold == 0 || !level.HasValue) return false;
            // Allow small fluctuations near the threshold without repeating alerts.
            if (level >= threshold + 5) low = false;
            if (low || level > threshold) return false;
            low = true;
            return true;
        }
    }

    static class BatteryIcon
    {
        const int Low = 20;

        /// <summary>Two batteries next to each other, one for each half.</summary>
        public static Bitmap Draw(int size, Color color, Battery battery)
        {
            var bitmap = new Bitmap(size, size);
            using (Graphics graphics = Graphics.FromImage(bitmap))
            {
                int gap = Math.Max(2, size / 8);
                int width = (size - gap) / 2;
                DrawBattery(graphics, new Rectangle(0, 0, width, size), color, battery.Left, battery.LeftCharging);
                DrawBattery(graphics, new Rectangle(size - width, 0, width, size), color, battery.Right, battery.RightCharging);
            }
            return bitmap;
        }

        static void DrawBattery(Graphics graphics, Rectangle area, Color color, int? level, bool charging)
        {
            if (level == null)
            {
                color = Color.FromArgb(110, color);
            }
            else if (charging)
            {
                color = color == Color.Black ? Color.FromArgb(0, 128, 65) : Color.FromArgb(65, 220, 130);
            }
            else if (level <= Low)
            {
                color = Color.FromArgb(255, 80, 70);
            }

            int line = Math.Max(1, area.Height / 16);
            using (var brush = new SolidBrush(color))
            {
                // The terminal
                int inset = Math.Max(2, area.Width / 3);
                graphics.FillRectangle(brush, area.X + inset, area.Y, area.Width - 2 * inset, line);

                // The outline
                area.Y += line;
                area.Height -= line;
                graphics.FillRectangle(brush, area.X, area.Y, area.Width, line);
                graphics.FillRectangle(brush, area.X, area.Bottom - line, area.Width, line);
                graphics.FillRectangle(brush, area.X, area.Y + line, line, area.Height - 2 * line);
                graphics.FillRectangle(brush, area.Right - line, area.Y + line, line, area.Height - 2 * line);

                // The charge
                area.Inflate(-2 * line, -2 * line);
                int charge = (area.Height * (level ?? 0) + 99) / 100;
                graphics.FillRectangle(brush, area.X, area.Bottom - charge, area.Width, charge);
            }
        }
    }

    // Sample by elapsed time, not keystrokes or tray refreshes. Each half has
    // its own discharge history because they can be charged independently.
    sealed class Discharge
    {
        struct Point
        {
            public DateTime Time;
            public int Level;
        }

        readonly List<Point> points = new List<Point>();

        public string[] Save()
        {
            return points.Select(p => p.Time.Ticks + "," + p.Level).ToArray();
        }

        public void Restore(string[] saved)
        {
            points.Clear();
            if (saved == null || saved.Length > 337) return;
            foreach (string row in saved)
            {
                string[] fields = row.Split(',');
                long ticks;
                int level;
                if (fields.Length != 2 || !long.TryParse(fields[0], out ticks) || ticks <= 0 ||
                    ticks > DateTime.MaxValue.Ticks || !int.TryParse(fields[1], out level) ||
                    level < 0 || level > 100 || (points.Count > 0 && ticks <= points.Last().Time.Ticks))
                {
                    points.Clear();
                    return;
                }
                points.Add(new Point { Time = new DateTime(ticks, DateTimeKind.Utc), Level = level });
            }
        }

        static bool Fresh(Battery b, int side, DateTime now)
        {
            var age = now - b.SampleTime[side];
            return b.Mv[side] != 0 && !b.Saturated[side] && age >= TimeSpan.Zero && age <= TimeSpan.FromMinutes(15);
        }

        public bool Observe(Battery b, int side, DateTime now)
        {
            if (!Fresh(b, side, now)) return false;
            var time = b.SampleTime[side];
            int level = (side == 0 ? b.Left : b.Right).Value;
            if (level > 100) return false;
            if (points.Count > 0 && points.Last().Time > now) points.Clear();
            if (points.Count > 0 && time <= points.Last().Time) return false;
            if (side == 0 ? b.LeftCharging : b.RightCharging)
            {
                if (points.Count == 0) return false;
                points.Clear();
                return true;
            }
            // A large rise can indicate a charge while the app was closed.
            if (points.Count > 0 && level >= points.Last().Level + 10) points.Clear();
            if (points.Count > 0 && time - points.Last().Time < TimeSpan.FromMinutes(30)) return false;
            points.RemoveAll(p => time - p.Time > TimeSpan.FromDays(7));
            points.Add(new Point { Time = time, Level = level });
            return true;
        }

        public string Estimate(Battery b, int side, DateTime now)
        {
            if (!Fresh(b, side, now) || (side == 0 ? b.LeftCharging : b.RightCharging)) return null;
            int level = (side == 0 ? b.Left : b.Right).Value;
            if (level == 0) return "<1h left";
            if (points.Count < 6 || points.Last().Time - points[0].Time < TimeSpan.FromHours(4))
                return "learning";

            // Require a sustained decline before fitting percentage against
            // elapsed hours. A single dip at either end cannot start a forecast.
            int start = points.Take(3).Select(p => p.Level).OrderBy(x => x).ElementAt(1);
            int end = points.Skip(points.Count - 3).Select(p => p.Level).OrderBy(x => x).ElementAt(1);
            if (start - end < 5) return "learning";
            DateTime origin = points[0].Time;
            double mean = points.Average(p => (p.Time - origin).TotalHours);
            double sum = 0, variance = 0;
            foreach (var p in points)
            {
                double x = (p.Time - origin).TotalHours - mean;
                sum += x * p.Level;
                variance += x * x;
            }
            if (sum >= 0) return "learning";
            double hours = level * variance / -sum;
            if (hours < 1) return "<1h left";
            if (hours < 48) return "~" + Math.Round(hours) + "h left";
            if (hours >= 2400) return ">99d left";
            return "~" + Math.Round(hours / 24) + "d left";
        }
    }

    sealed class BatteryLog
    {
        readonly DateTime[] last = new DateTime[2];
        readonly string file;

        public BatteryLog(string path = null)
        {
            file = path ?? Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData),
                                        "TotemTray", "battery.csv");
        }

        public void Append(Battery b)
        {
            for (int i = 0; i < 2; i++)
            {
                DateTime sample = b.SampleTime[i];
                // Timestamps reconstructed from whole seconds can differ by one second.
                if (sample <= last[i].AddSeconds(2) || b.Saturated[i]) continue;
                Directory.CreateDirectory(Path.GetDirectoryName(file));
                using (var writer = new StreamWriter(file, true))
                {
                    if (writer.BaseStream.Length == 0)
                        writer.WriteLine("sample_utc,source,side,mV,percent,charging");
                    writer.WriteLine("{0:yyyy-MM-ddTHH:mm:ssZ},{1},{2},{3},{4},{5}",
                        sample, b.Source, i == 0 ? "left" : "right", b.Mv[i],
                        i == 0 ? b.Left : b.Right, i == 0 ? b.LeftCharging : b.RightCharging);
                }
                last[i] = sample;
            }
        }
    }

    class Battery
    {
        const byte Unknown = 255;
        public static readonly Battery NoData = new Battery(Unknown, Unknown, DateTime.MinValue);

        /// <summary>Percent, or null if it is unknown.</summary>
        public readonly int? Left, Right;
        public readonly bool LeftCharging, RightCharging;
        /// <summary>Without any data, it is the lowest possible time.</summary>
        public readonly DateTime Time;
        public readonly int[] Mv = new int[2];
        public readonly DateTime[] SampleTime = new DateTime[2];
        public readonly bool[] Saturated = new bool[2];
        public readonly string Source;

        public Battery(byte left, byte right, DateTime time, byte[] data = null, int offset = 0, string source = null)
        {
            // Both transports use bit 7 for charging. Unknown (0xff) also has that bit set.
            Left = left == Unknown ? (int?)null : left & 0x7f;
            Right = right == Unknown ? (int?)null : right & 0x7f;
            LeftCharging = Left.HasValue && (left & 0x80) != 0;
            RightCharging = Right.HasValue && (right & 0x80) != 0;
            Time = Left == null && Right == null ? DateTime.MinValue : time;
            Source = source;
            DateTime now = DateTime.UtcNow;
            for (int i = 0; i < 2 && data != null && offset + 4 <= data.Length; i++, offset += 4)
            {
                int mv = BitConverter.ToUInt16(data, offset);
                if (mv < 1000 || mv > 5095 || (i == 0 ? Left : Right) == null) continue;
                int seconds = BitConverter.ToUInt16(data, offset + 2);
                Mv[i] = mv;
                Saturated[i] = seconds == ushort.MaxValue;
                SampleTime[i] = now.AddSeconds(-seconds);
            }
        }

        public bool IsComplete
        {
            get { return Left != null && Right != null; }
        }

        public override string ToString()
        {
            return ToString(false);
        }

        public string ToString(bool showVoltage, string[] estimates = null)
        {
            if (Left == null && Right == null)
            {
                return "no data yet";
            }
            if (Mv[0] != 0 || Mv[1] != 0)
                return "L " + Detail(0, Left, LeftCharging, showVoltage, estimates) +
                       "\nR " + Detail(1, Right, RightCharging, showVoltage, estimates);
            string text = "left " + Format(Left, LeftCharging) + ", right " + Format(Right, RightCharging);
            TimeSpan age = DateTime.UtcNow - Time;
            if (age.TotalDays >= 2)
            {
                text += "\n" + (int)age.TotalDays + " days ago";
            }
            else if (age.TotalHours >= 1)
            {
                text += "\n" + (int)age.TotalHours + " h ago";
            }
            return text;
        }

        string Detail(int i, int? level, bool charging, bool showVoltage, string[] estimates)
        {
            if (Mv[i] == 0) return Format(level, charging);
            var age = DateTime.UtcNow - SampleTime[i];
            string elapsed = Saturated[i] ? "18h+" : age.TotalHours >= 1 ? (int)age.TotalHours + "h" :
                age.TotalMinutes >= 1 ? (int)age.TotalMinutes + "m" : Math.Max(0, (int)age.TotalSeconds) + "s";
            string estimate = estimates == null || estimates[i] == null ? "" : " " + estimates[i];
            return Format(level, charging) + (showVoltage ? " " + Mv[i] + "mV" : "") + " " + elapsed + estimate;
        }

        static string Format(int? level, bool charging)
        {
            return level == null ? "unknown" : level + "%" + (charging ? " charging" : "");
        }
    }

    class Reader
    {
        string[] keyboards = new string[0];
        DateTime nextQuestion;
        Battery answer;

        /// <summary>Returns null if there is neither the keyboard nor a dongle.</summary>
        public Battery Read()
        {
            // With Bluetooth, the keyboard is there only while it is connected.
            string[] found = Hid.Find(Keyboard.ProductId);
            if (!found.SequenceEqual(keyboards))
            {
                keyboards = found;
                nextQuestion = DateTime.MinValue;
                answer = found.Length > 0 ? Battery.NoData : null;
            }
            if (DateTime.UtcNow >= nextQuestion)
            {
                Battery battery = keyboards.Select(Keyboard.Ask).FirstOrDefault(b => b != null);
                answer = battery ?? answer;
                // Each question costs the keyboard a bit of its battery.
                bool isComplete = battery != null && battery.IsComplete;
                nextQuestion = DateTime.UtcNow.AddSeconds(isComplete ? 300 : 10);
            }

            Battery dongle = Hid.Find(Dongle.ProductId).Select(Dongle.Read).FirstOrDefault(b => b != null);
            return new[] { answer, dongle }.Where(b => b != null).OrderByDescending(b => b.Time).FirstOrDefault();
        }
    }

    /// <summary>The keyboard itself, connected over Bluetooth or a cable.</summary>
    static class Keyboard
    {
        public const string ProductId = "4643";

        // The keyboard answers in the same place as to Vial, see vendor/rmk/src/host/via/mod.rs.
        const ushort UsagePage = 0xFF60;
        const int ReportSize = 32;
        static readonly byte[] Question = { 8, 0, 1, 255, 255 };
        static readonly TimeSpan Timeout = TimeSpan.FromSeconds(3);

        public static Battery Ask(string path)
        {
            if (Hid.ReadUsagePage(path) != UsagePage)
            {
                return null;
            }
            // Fails while Vial is open, because Vial would take the answer for its own.
            using (SafeFileHandle device = Hid.OpenExclusively(path))
            {
                if (device.IsInvalid)
                {
                    return null;
                }
                // The first byte is the ID of the report. This one has none.
                var question = new byte[1 + ReportSize];
                Question.CopyTo(question, 1);
                var answer = new byte[1 + ReportSize];
                try
                {
                    using (var stream = new FileStream(device, FileAccess.ReadWrite, 1, true))
                    {
                        if (stream.WriteAsync(question, 0, question.Length).Wait(Timeout)
                            && stream.ReadAsync(answer, 0, answer.Length).Wait(Timeout)
                            && answer.Take(4).SequenceEqual(question.Take(4)))
                        {
                            return new Battery(answer[4], answer[5], DateTime.UtcNow, answer, 6, "BLE/USB");
                        }
                    }
                }
                // The keyboard has been disconnected.
                catch (IOException) { }
                catch (AggregateException) { }
                return null;
            }
        }
    }

    /// <summary>The dongle remembers what the keyboard sent with the last key press.</summary>
    static class Dongle
    {
        public const string ProductId = "4644";

        // See dongle/src/usb.rs.
        const ushort UsagePage = 0xFFBA;
        const int ReportSize = 12;

        public static Battery Read(string path)
        {
            if (Hid.ReadUsagePage(path) != UsagePage) return null;
            byte[] report = Hid.ReadFeature(path, ReportSize) ?? Hid.ReadFeature(path, 4);
            if (report == null)
            {
                return null;
            }
            int minutes = report[2] | report[3] << 8;
            return new Battery(report[0], report[1], DateTime.UtcNow.AddMinutes(-minutes), report, 4, "dongle");
        }
    }

    static class Hid
    {
        const int Success = 0;
        const int BufferTooSmall = 0x1A;
        const int CapabilitiesSuccess = 0x110000;
        const uint ReadWrite = 0xC0000000;
        const uint Overlapped = 0x40000000;

        /// <summary>Paths to everything that the connected keyboard or dongle consists of.</summary>
        public static string[] Find(string productId)
        {
            Guid hid;
            HidD_GetHidGuid(out hid);
            char[] paths;
            int result;
            do
            {
                int length;
                if (CM_Get_Device_Interface_List_Size(out length, ref hid, null, 0) != Success)
                {
                    return new string[0];
                }
                paths = new char[length];
                result = CM_Get_Device_Interface_List(ref hid, null, paths, length, 0);
            }
            while (result == BufferTooSmall);

            // "vid_4c4b&pid_4643" with USB, "vid&024c4b_pid&4643" with Bluetooth
            var id = new Regex("vid[_&](02)?4c4b[_&]pid[_&]" + productId, RegexOptions.IgnoreCase);
            return new string(paths).Split('\0').Where(path => id.IsMatch(path)).ToArray();
        }

        public static ushort ReadUsagePage(string path)
        {
            using (SafeFileHandle device = OpenForQueries(path))
            {
                IntPtr description;
                if (device.IsInvalid || !HidD_GetPreparsedData(device, out description))
                {
                    return 0;
                }
                // HIDP_CAPS, it starts with the usage and the usage page.
                var capabilities = new ushort[32];
                int result = HidP_GetCaps(description, capabilities);
                HidD_FreePreparsedData(description);
                return result == CapabilitiesSuccess ? capabilities[1] : (ushort)0;
            }
        }

        public static byte[] ReadFeature(string path, int size)
        {
            using (SafeFileHandle device = OpenForQueries(path))
            {
                // The first byte is the ID of the report. This one has none.
                var report = new byte[1 + size];
                bool isRead = !device.IsInvalid && HidD_GetFeature(device, report, report.Length);
                return isRead ? report.Skip(1).ToArray() : null;
            }
        }

        static SafeFileHandle OpenForQueries(string path)
        {
            return CreateFile(path, 0, FileShare.ReadWrite, IntPtr.Zero, FileMode.Open, 0, IntPtr.Zero);
        }

        public static SafeFileHandle OpenExclusively(string path)
        {
            return CreateFile(path, ReadWrite, FileShare.None, IntPtr.Zero, FileMode.Open, Overlapped, IntPtr.Zero);
        }

        [DllImport("kernel32.dll", CharSet = CharSet.Unicode)]
        static extern SafeFileHandle CreateFile(string path, uint access, FileShare share, IntPtr security, FileMode mode, uint flags, IntPtr template);

        [DllImport("cfgmgr32.dll", CharSet = CharSet.Unicode)]
        static extern int CM_Get_Device_Interface_List_Size(out int length, ref Guid interfaceClass, string deviceId, int flags);

        [DllImport("cfgmgr32.dll", CharSet = CharSet.Unicode)]
        static extern int CM_Get_Device_Interface_List(ref Guid interfaceClass, string deviceId, [Out] char[] paths, int length, int flags);

        [DllImport("hid.dll")]
        static extern void HidD_GetHidGuid(out Guid guid);

        [DllImport("hid.dll")]
        [return: MarshalAs(UnmanagedType.U1)]
        static extern bool HidD_GetPreparsedData(SafeFileHandle device, out IntPtr description);

        [DllImport("hid.dll")]
        [return: MarshalAs(UnmanagedType.U1)]
        static extern bool HidD_FreePreparsedData(IntPtr description);

        [DllImport("hid.dll")]
        static extern int HidP_GetCaps(IntPtr description, [Out] ushort[] capabilities);

        [DllImport("hid.dll")]
        [return: MarshalAs(UnmanagedType.U1)]
        static extern bool HidD_GetFeature(SafeFileHandle device, [In, Out] byte[] report, int length);
    }
}
