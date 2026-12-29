// Shows the battery of both halves of the keyboard in the notification area of Windows.
// Works over Bluetooth, over a USB cable and with the USB dongle.
//
// `build.cmd` compiles it with the compiler that is a part of Windows (C# 5).

using System;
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
[assembly: AssemblyVersion("1.2.0")]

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
        string shown;

        public Tray(WaitHandle quit)
        {
            autostart.Click += delegate { ToggleAutostart(Application.ExecutablePath); };
            var exit = new MenuItem("Exit", delegate { ExitThread(); });
            icon.ContextMenu = new ContextMenu(new[] { status, new MenuItem("-"), AlertMenu(), autostart, exit });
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

        void Show(Battery battery)
        {
            string text = "Totem: " + (battery == null ? "not connected" : battery.ToString());
            int size = SystemInformation.SmallIconSize.Width;
            bool isLight = Equals(Registry.GetValue(@"HKEY_CURRENT_USER\" + ThemeKey, "SystemUsesLightTheme", 0), 1);

            string wanted = text + size + isLight;
            if (wanted == shown)
            {
                return;
            }
            shown = wanted;
            icon.Text = text.Length > 63 ? text.Split('\n')[0] : text;
            status.Text = text.Replace('\n', ' ');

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
                icon.ShowBalloonTip(10000, "Totem: Low battery", battery.ToString(), ToolTipIcon.Warning);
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

    class Battery
    {
        const byte Unknown = 255;
        public static readonly Battery NoData = new Battery(Unknown, Unknown, DateTime.MinValue);

        /// <summary>Percent, or null if it is unknown.</summary>
        public readonly int? Left, Right;
        public readonly bool LeftCharging, RightCharging;
        /// <summary>Without any data, it is the lowest possible time.</summary>
        public readonly DateTime Time;

        public Battery(byte left, byte right, DateTime time)
        {
            // Both transports use bit 7 for charging. Unknown (0xff) also has that bit set.
            Left = left == Unknown ? (int?)null : left & 0x7f;
            Right = right == Unknown ? (int?)null : right & 0x7f;
            LeftCharging = Left.HasValue && (left & 0x80) != 0;
            RightCharging = Right.HasValue && (right & 0x80) != 0;
            Time = Left == null && Right == null ? DateTime.MinValue : time;
        }

        public bool IsComplete
        {
            get { return Left != null && Right != null; }
        }

        public override string ToString()
        {
            if (Left == null && Right == null)
            {
                return "no data yet";
            }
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
                            return new Battery(answer[4], answer[5], DateTime.UtcNow);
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
        const int ReportSize = 4;

        public static Battery Read(string path)
        {
            byte[] report = Hid.ReadUsagePage(path) == UsagePage ? Hid.ReadFeature(path, ReportSize) : null;
            if (report == null)
            {
                return null;
            }
            int minutes = report[2] | report[3] << 8;
            return new Battery(report[0], report[1], DateTime.UtcNow.AddMinutes(-minutes));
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
