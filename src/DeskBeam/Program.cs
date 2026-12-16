namespace DeskBeam;

internal static class Program
{
    [STAThread]
    private static void Main()
    {
        using var mutex = new Mutex(initiallyOwned: true, @"Local\DeskBeam_SingleInstance", out bool createdNew);
        if (!createdNew)
        {
            return; // Another DeskBeam is already running in this session.
        }

        ApplicationConfiguration.Initialize(); // PerMonitorV2 DPI (see ApplicationHighDpiMode in csproj)
        Application.Run(new TrayApplicationContext());

        GC.KeepAlive(mutex);
    }
}
