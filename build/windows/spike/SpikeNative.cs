// Native helpers for the Windows research spike (windows-spike.yml), loaded by
// Spike.psm1 with Add-Type. Research only: nothing here is shipped.
using System;
using System.ComponentModel;
using System.Diagnostics;
using System.IO;
using System.Net;
using System.Net.Security;
using System.Net.Sockets;
using System.Runtime.InteropServices;
using System.Security.Cryptography.X509Certificates;
using System.Text;
using System.Threading;
using System.Threading.Tasks;

public sealed class SpikeRun
{
    public int Code;
    public bool TimedOut;
    public string Output = "";
}

public sealed class SpikeJob
{
    public IntPtr Handle;
    public IntPtr Process;
    public int Pid;
}

public static class SpikeNative
{
    const uint CREATE_SUSPENDED = 0x00000004;
    const uint CREATE_NO_WINDOW = 0x08000000;
    const uint PROCESS_QUERY_LIMITED_INFORMATION = 0x1000;
    const int JobObjectBasicAccountingInformation = 1;

    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
    struct STARTUPINFO
    {
        public int cb;
        public string lpReserved;
        public string lpDesktop;
        public string lpTitle;
        public int dwX, dwY, dwXSize, dwYSize, dwXCountChars, dwYCountChars, dwFillAttribute, dwFlags;
        public short wShowWindow, cbReserved2;
        public IntPtr lpReserved2, hStdInput, hStdOutput, hStdError;
    }

    [StructLayout(LayoutKind.Sequential)]
    struct PROCESS_INFORMATION
    {
        public IntPtr hProcess;
        public IntPtr hThread;
        public int dwProcessId;
        public int dwThreadId;
    }

    [StructLayout(LayoutKind.Sequential)]
    struct JOBOBJECT_BASIC_ACCOUNTING_INFORMATION
    {
        public long TotalUserTime, TotalKernelTime, ThisPeriodTotalUserTime, ThisPeriodTotalKernelTime;
        public uint TotalPageFaultCount, TotalProcesses, ActiveProcesses, TotalTerminatedProcesses;
    }

    [DllImport("kernel32.dll", SetLastError = true, CharSet = CharSet.Unicode)]
    static extern IntPtr CreateJobObjectW(IntPtr attributes, string name);

    [DllImport("kernel32.dll", SetLastError = true)]
    static extern bool AssignProcessToJobObject(IntPtr job, IntPtr process);

    [DllImport("kernel32.dll", SetLastError = true)]
    static extern bool TerminateJobObject(IntPtr job, uint exitCode);

    [DllImport("kernel32.dll", SetLastError = true)]
    static extern bool QueryInformationJobObject(IntPtr job, int infoClass,
        out JOBOBJECT_BASIC_ACCOUNTING_INFORMATION info, int length, IntPtr returnLength);

    [DllImport("kernel32.dll", SetLastError = true)]
    static extern bool IsProcessInJob(IntPtr process, IntPtr job, out bool result);

    [DllImport("kernel32.dll", SetLastError = true)]
    static extern IntPtr OpenProcess(uint access, bool inherit, int pid);

    [DllImport("kernel32.dll", SetLastError = true)]
    static extern uint ResumeThread(IntPtr thread);

    [DllImport("kernel32.dll", SetLastError = true)]
    static extern bool TerminateProcess(IntPtr process, uint exitCode);

    [DllImport("kernel32.dll", SetLastError = true)]
    static extern bool CloseHandle(IntPtr handle);

    [DllImport("kernel32.dll", SetLastError = true, CharSet = CharSet.Unicode)]
    static extern bool CreateProcessW(string application, StringBuilder commandLine,
        IntPtr processAttributes, IntPtr threadAttributes, bool inheritHandles, uint flags,
        IntPtr environment, string currentDirectory, ref STARTUPINFO startupInfo,
        out PROCESS_INFORMATION processInformation);

    // The MSVCRT quoting rules CommandLineToArgvW and the C runtime both read.
    public static string Quote(string arg)
    {
        if (arg.Length > 0 && arg.IndexOfAny(new[] { ' ', '\t', '\n', '\v', '"' }) < 0)
        {
            return arg;
        }
        var sb = new StringBuilder("\"");
        int slashes = 0;
        foreach (char c in arg)
        {
            if (c == '\\')
            {
                slashes++;
                continue;
            }
            if (c == '"')
            {
                sb.Append('\\', slashes * 2 + 1).Append('"');
            }
            else
            {
                sb.Append('\\', slashes).Append(c);
            }
            slashes = 0;
        }
        sb.Append('\\', slashes * 2).Append('"');
        return sb.ToString();
    }

    // Starts the program suspended, puts it in a new Job, then lets it run, so
    // every child it spawns is in the Job from the start. It inherits this
    // process's environment and gets no console.
    public static SpikeJob StartInJob(string exe, string[] args, string cwd)
    {
        IntPtr job = CreateJobObjectW(IntPtr.Zero, null);
        if (job == IntPtr.Zero)
        {
            throw new Win32Exception();
        }
        var line = new StringBuilder(Quote(exe));
        foreach (var a in args)
        {
            line.Append(' ').Append(Quote(a));
        }
        var si = new STARTUPINFO();
        si.cb = Marshal.SizeOf(typeof(STARTUPINFO));
        PROCESS_INFORMATION pi;
        if (!CreateProcessW(exe, line, IntPtr.Zero, IntPtr.Zero, false,
                CREATE_SUSPENDED | CREATE_NO_WINDOW, IntPtr.Zero, cwd, ref si, out pi))
        {
            var e = new Win32Exception();
            CloseHandle(job);
            throw e;
        }
        if (!AssignProcessToJobObject(job, pi.hProcess))
        {
            var e = new Win32Exception();
            TerminateProcess(pi.hProcess, 1);
            CloseHandle(pi.hThread);
            CloseHandle(pi.hProcess);
            CloseHandle(job);
            throw e;
        }
        ResumeThread(pi.hThread);
        CloseHandle(pi.hThread);
        return new SpikeJob { Handle = job, Process = pi.hProcess, Pid = pi.dwProcessId };
    }

    public static int ActiveProcesses(SpikeJob job)
    {
        JOBOBJECT_BASIC_ACCOUNTING_INFORMATION info;
        if (!QueryInformationJobObject(job.Handle, JobObjectBasicAccountingInformation, out info,
                Marshal.SizeOf(typeof(JOBOBJECT_BASIC_ACCOUNTING_INFORMATION)), IntPtr.Zero))
        {
            throw new Win32Exception();
        }
        return (int)info.ActiveProcesses;
    }

    public static bool InJob(SpikeJob job, int pid)
    {
        IntPtr h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid);
        if (h == IntPtr.Zero)
        {
            throw new Win32Exception();
        }
        try
        {
            bool result;
            if (!IsProcessInJob(h, job.Handle, out result))
            {
                throw new Win32Exception();
            }
            return result;
        }
        finally
        {
            CloseHandle(h);
        }
    }

    public static void Terminate(SpikeJob job)
    {
        if (!TerminateJobObject(job.Handle, 1))
        {
            throw new Win32Exception();
        }
    }

    // Runs a tool to its end with an argument list (no shell). Output is stdout
    // then stderr. A child that keeps the pipes open (pg_ctl's postgres) does
    // not hang the call: the tool's own exit is what is waited for.
    public static SpikeRun Run(string exe, string[] args, string cwd, int timeoutMs)
    {
        var psi = new ProcessStartInfo(exe)
        {
            UseShellExecute = false,
            RedirectStandardOutput = true,
            RedirectStandardError = true,
            RedirectStandardInput = true,
            CreateNoWindow = true,
            WorkingDirectory = cwd,
        };
        foreach (var a in args)
        {
            psi.ArgumentList.Add(a);
        }
        var run = new SpikeRun();
        using (var p = Process.Start(psi))
        {
            p.StandardInput.Close();
            Task<string> stdout = p.StandardOutput.ReadToEndAsync();
            Task<string> stderr = p.StandardError.ReadToEndAsync();
            if (!p.WaitForExit(timeoutMs))
            {
                run.TimedOut = true;
                try
                {
                    p.Kill(true);
                }
                catch (InvalidOperationException)
                {
                }
                p.WaitForExit(10000);
            }
            run.Code = p.HasExited ? p.ExitCode : -1;
            if (Task.WaitAll(new Task[] { stdout, stderr }, 10000))
            {
                run.Output = stdout.Result + stderr.Result;
            }
            else
            {
                run.Output = "(output not captured: a child process kept the pipes open)";
            }
        }
        return run;
    }

    // Starts a long-running program with an argument list; its stdout and stderr
    // go to the log file. Stdin stays open so no program sees end of input.
    public static Process StartLogged(string exe, string[] args, string cwd, string log)
    {
        var psi = new ProcessStartInfo(exe)
        {
            UseShellExecute = false,
            RedirectStandardOutput = true,
            RedirectStandardError = true,
            RedirectStandardInput = true,
            CreateNoWindow = true,
            WorkingDirectory = cwd,
        };
        foreach (var a in args)
        {
            psi.ArgumentList.Add(a);
        }
        var writer = new StreamWriter(log, true, new UTF8Encoding(false)) { AutoFlush = true };
        var gate = new object();
        var p = new Process { StartInfo = psi };
        DataReceivedEventHandler sink = (sender, e) =>
        {
            if (e.Data != null)
            {
                lock (gate)
                {
                    writer.WriteLine(e.Data);
                }
            }
        };
        p.OutputDataReceived += sink;
        p.ErrorDataReceived += sink;
        p.Start();
        p.BeginOutputReadLine();
        p.BeginErrorReadLine();
        return p;
    }

    // A one-message SMTP sink on 127.0.0.1: enough of the dialogue for PHP's
    // Windows mail(). The transcript (client lines) goes to the file.
    public static Thread StartSmtpSink(int port, string transcript)
    {
        var listener = new TcpListener(IPAddress.Loopback, port);
        listener.Start();
        var t = new Thread(() =>
        {
            try
            {
                using (var client = listener.AcceptTcpClient())
                using (var stream = client.GetStream())
                using (var reader = new StreamReader(stream, Encoding.ASCII))
                using (var writer = new StreamWriter(stream, Encoding.ASCII) { NewLine = "\r\n", AutoFlush = true })
                using (var log = new StreamWriter(transcript, false, new UTF8Encoding(false)) { AutoFlush = true })
                {
                    client.ReceiveTimeout = 30000;
                    writer.WriteLine("220 sink.ck.test ESMTP");
                    bool data = false;
                    string line;
                    while ((line = reader.ReadLine()) != null)
                    {
                        log.WriteLine("C: " + line);
                        if (data)
                        {
                            if (line == ".")
                            {
                                data = false;
                                writer.WriteLine("250 queued");
                            }
                            continue;
                        }
                        string verb = (line.Length >= 4 ? line.Substring(0, 4) : line).ToUpperInvariant();
                        if (verb == "DATA")
                        {
                            data = true;
                            writer.WriteLine("354 go ahead");
                        }
                        else if (verb == "QUIT")
                        {
                            writer.WriteLine("221 bye");
                            break;
                        }
                        else
                        {
                            writer.WriteLine("250 ok");
                        }
                    }
                }
            }
            catch (Exception e)
            {
                File.AppendAllText(transcript, "sink error: " + e.Message + "\n");
            }
            finally
            {
                listener.Stop();
            }
        });
        t.IsBackground = true;
        t.Start();
        return t;
    }

    static void AppendChain(StringBuilder sb, X509Chain chain)
    {
        foreach (var s in chain.ChainStatus)
        {
            sb.AppendLine("chain status: " + s.Status + ": " + s.StatusInformation.Trim());
        }
        foreach (var el in chain.ChainElements)
        {
            sb.AppendLine("element: " + el.Certificate.Subject);
            foreach (var s in el.ChainElementStatus)
            {
                sb.AppendLine("  status: " + s.Status + ": " + s.StatusInformation.Trim());
            }
        }
    }

    // A TLS handshake to 127.0.0.1:port under the given server name, validated by
    // Windows (CertGetCertificateChain, the engine Schannel, Edge and Chrome use).
    // Revocation is not checked, as `curl --ssl-no-revoke`. The handshake is let
    // through so the verdict can be recorded; "policy errors: None" means trusted.
    public static string TlsProbe(string host, int port)
    {
        var sb = new StringBuilder();
        try
        {
            using (var tcp = new TcpClient())
            {
                tcp.Connect(IPAddress.Loopback, port);
                RemoteCertificateValidationCallback check = (sender, cert, chain, errors) =>
                {
                    sb.AppendLine("policy errors: " + errors);
                    if (chain != null)
                    {
                        AppendChain(sb, chain);
                    }
                    return true;
                };
                using (var ssl = new SslStream(tcp.GetStream(), false, check))
                {
                    ssl.AuthenticateAsClient(host);
                    sb.AppendLine("handshake: ok, " + ssl.SslProtocol);
                }
            }
        }
        catch (Exception e)
        {
            sb.AppendLine("handshake: " + e.GetType().Name + ": " + e.Message);
        }
        return sb.ToString();
    }

    // Builds the certificate's chain against the machine's stores, revocation off.
    public static string ChainProbe(string certPath)
    {
        var sb = new StringBuilder();
        using (var cert = X509Certificate2.CreateFromPem(File.ReadAllText(certPath)))
        using (var chain = new X509Chain())
        {
            chain.ChainPolicy.RevocationMode = X509RevocationMode.NoCheck;
            sb.AppendLine("build: " + chain.Build(cert));
            AppendChain(sb, chain);
        }
        return sb.ToString();
    }
}
