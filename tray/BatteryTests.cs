// Compile with TotemTray.cs and /main:BatteryTests using the .NET Framework compiler.
using System;
using System.IO;
using TotemTray;

class BatteryTests
{
    static void Check(bool ok)
    {
        if (!ok) throw new Exception("Unexpected battery data");
    }

    static Battery Sample(DateTime time, byte left, byte right)
    {
        var b = new Battery(left, right, time, new byte[] { 104, 16, 0, 0, 216, 14, 0, 0 });
        b.SampleTime[0] = b.SampleTime[1] = time;
        return b;
    }

    static void TestDischarge()
    {
        var start = DateTime.UtcNow.AddHours(-10);
        var left = new Discharge();
        var right = new Discharge();
        var flat = new Discharge();
        var now = start;
        Battery b = null;
        for (int i = 0; i <= 8; i++)
        {
            now = start.AddMinutes(i * 30);
            b = Sample(now, (byte)(80 - 2 * i), (byte)(80 - i));
            Check(left.Observe(b, 0, now) && right.Observe(b, 1, now));
            Check(!left.Observe(b, 0, now.AddMinutes(1)));
            if (i < 8) Check(left.Estimate(b, 0, now) == "learning");
            var spike = Sample(now, (byte)(i == 8 ? 60 : 80), 0);
            flat.Observe(spike, 0, now);
            Check(flat.Estimate(spike, 0, now) == "learning");
        }
        Check(left.Estimate(b, 0, now) == "~16h left");
        Check(right.Estimate(b, 1, now) == "~36h left");
        Check(left.Estimate(b, 0, now.AddMinutes(16)) == null);
        var resumed = new Discharge();
        resumed.Restore(left.Save());
        Check(resumed.Estimate(b, 0, now) == "~16h left");
        var estimates = new[] { left.Estimate(b, 0, now), right.Estimate(b, 1, now) };
        Check(!b.ToString().Contains("left") && b.ToString(true, estimates).Contains("~36h left"));
        Check(!b.ToString(false, estimates).Contains("mV"));
        var charged = Sample(now.AddMinutes(1), 0x80 | 65, 72);
        Check(left.Observe(charged, 0, charged.Time) && left.Save().Length == 0);
        Check(left.Estimate(charged, 0, charged.Time) == null);
        Check(right.Estimate(charged, 1, charged.Time) == "~36h left");
        var rise = Sample(now.AddHours(1), 90, 72);
        Check(resumed.Observe(rise, 0, rise.Time) && resumed.Estimate(rise, 0, rise.Time) == "learning");
        resumed.Restore(new[] { "broken" });
        Check(resumed.Save().Length == 0);
        var slow = new Discharge();
        for (int i = 0; i <= 8; i++)
        {
            var point = Sample(start.AddHours(i), (byte)(80 - i), 0);
            slow.Observe(point, 0, point.Time);
            if (i == 8) Check(slow.Estimate(point, 0, point.Time) == "~3d left");
        }
        Console.WriteLine("Discharge estimates, persistence, stale data and charging OK");
    }

    static void Main()
    {
        TestDischarge();
        var old = new Battery(255, 0x80 | 20, DateTime.UtcNow);
        Check(old.Left == null && old.RightCharging && old.Right == 20 && old.Mv[1] == 0);
        var data = new byte[] { 228, 228, 0, 0, 104, 16, 5, 0, 216, 14, 120, 0 };
        var b = new Battery(data[0], data[1], DateTime.UtcNow, data, 4, "dongle");
        Check(b.Mv[0] == 4200 && b.Mv[1] == 3800 && b.LeftCharging && b.RightCharging);
        Check(!b.ToString().Contains("mV") && b.ToString().Contains("100% charging 2m"));
        Check(b.ToString(true).Contains("4200mV") && b.ToString(true).Contains("3800mV 2m"));
        Check(b.ToString(false) == b.ToString() && old.ToString(true) == old.ToString());
        var path = Path.GetTempFileName();
        try
        {
            var log = new BatteryLog(path);
            log.Append(old);
            log.Append(b);
            log.Append(new Battery(data[0], data[1], DateTime.UtcNow, data, 4, "dongle"));
            data[6] = 255;
            data[7] = 255;
            var stale = new Battery(data[0], data[1], DateTime.UtcNow, data, 4, "dongle");
            Check(("Totem: " + stale.ToString(true)).Length <= 63 && stale.ToString().Contains("18h+"));
            log.Append(stale);
            var lines = File.ReadAllLines(path);
            Check(lines.Length == 3 && lines[1].Contains(",dongle,left,4200,100,True"));
            Check(lines[2].Contains(",dongle,right,3800,100,True"));
        }
        finally { File.Delete(path); }
        Console.WriteLine("Battery tooltip, legacy reports and CSV OK");
    }
}
