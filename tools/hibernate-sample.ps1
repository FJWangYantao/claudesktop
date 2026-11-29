param(
    [Parameter(Mandatory=$true)][int]$ProcessId,
    [Parameter(Mandatory=$true)][string]$Directory,
    [int]$IntervalMs = 100,
    [switch]$LiveTree
)
$ErrorActionPreference = 'Stop'
Add-Type @'
using System;
using System.Runtime.InteropServices;
using System.Collections.Generic;
using System.ComponentModel;
using System.Diagnostics;
public static class HibernateSample {
    [StructLayout(LayoutKind.Sequential)]
    public struct Memory {
        public uint cb, faults;
        public UIntPtr peakWorkingSet, workingSet, peakPagedPool, pagedPool;
        public UIntPtr peakNonPagedPool, nonPagedPool, pagefile, peakPagefile, privateBytes;
    }
    [StructLayout(LayoutKind.Sequential)]
    public struct Io {
        public ulong readOps, writeOps, otherOps, readBytes, writeBytes, otherBytes;
    }
    [DllImport("kernel32.dll", SetLastError=true)]
    public static extern IntPtr OpenProcess(uint access, bool inherit, uint pid);
    [DllImport("kernel32.dll")]
    public static extern bool CloseHandle(IntPtr handle);
    [DllImport("psapi.dll", SetLastError=true)]
    public static extern bool GetProcessMemoryInfo(IntPtr process, ref Memory memory, uint size);
    [DllImport("kernel32.dll", SetLastError=true)]
    public static extern bool GetProcessIoCounters(IntPtr process, out Io io);
    [StructLayout(LayoutKind.Sequential, CharSet=CharSet.Unicode)]
    struct ProcessEntry {
        public uint size, usage, pid;
        public UIntPtr defaultHeap;
        public uint moduleId, threads, parent;
        public int priority;
        public uint flags;
        [MarshalAs(UnmanagedType.ByValTStr, SizeConst=260)] public string name;
    }
    public struct TreeSample {
        public long pb, ws;
        public int count, rootThreads;
    }
    [DllImport("kernel32.dll", SetLastError=true)]
    static extern IntPtr CreateToolhelp32Snapshot(uint flags, uint pid);
    [DllImport("kernel32.dll", EntryPoint="Process32FirstW", CharSet=CharSet.Unicode, SetLastError=true)]
    static extern bool Process32First(IntPtr snapshot, ref ProcessEntry entry);
    [DllImport("kernel32.dll", EntryPoint="Process32NextW", CharSet=CharSet.Unicode, SetLastError=true)]
    static extern bool Process32Next(IntPtr snapshot, ref ProcessEntry entry);

    public static TreeSample ProcessTree(Process root) {
        const uint snapshotProcesses = 2;
        var entries = new Dictionary<uint, List<ProcessEntry>>();
        var result = new TreeSample {
            pb = root.PrivateMemorySize64, ws = root.WorkingSet64, count = 1
        };
        IntPtr snapshot = CreateToolhelp32Snapshot(snapshotProcesses, 0);
        if (snapshot == new IntPtr(-1)) throw new Win32Exception();
        try {
            var entry = new ProcessEntry { size = (uint)Marshal.SizeOf(typeof(ProcessEntry)) };
            if (!Process32First(snapshot, ref entry)) throw new Win32Exception();
            do {
                if (entry.pid == (uint)root.Id) result.rootThreads = (int)entry.threads;
                List<ProcessEntry> children;
                if (!entries.TryGetValue(entry.parent, out children)) {
                    children = new List<ProcessEntry>();
                    entries.Add(entry.parent, children);
                }
                children.Add(entry);
            } while (Process32Next(snapshot, ref entry));
        } finally {
            CloseHandle(snapshot);
        }
        if (result.rootThreads == 0) throw new InvalidOperationException("Root missing from process snapshot");
        AddChildren((uint)root.Id, root.StartTime, entries, new HashSet<uint> { (uint)root.Id }, ref result);
        return result;
    }

    static void AddChildren(uint parent, DateTime started, Dictionary<uint, List<ProcessEntry>> entries, HashSet<uint> seen, ref TreeSample result) {
        List<ProcessEntry> children;
        if (!entries.TryGetValue(parent, out children)) return;
        foreach (var entry in children) {
            if (!seen.Add(entry.pid)) continue;
            try {
                using (var child = Process.GetProcessById((int)entry.pid)) {
                    // Windows 保留已经退出的父 PID。采样时排除该 PID 本轮创建前的进程。
                    DateTime childStarted = child.StartTime;
                    if (childStarted < started) continue;
                    long pb = child.PrivateMemorySize64;
                    long ws = child.WorkingSet64;
                    result.pb += pb;
                    result.ws += ws;
                    result.count++;
                    AddChildren(entry.pid, childStarted, entries, seen, ref result);
                }
            } catch (ArgumentException) {
            } catch (InvalidOperationException) {
            } catch (Win32Exception) {
                // 短命子进程可能在快照与取数之间退出。
            }
        }
    }
}
'@
$out = Join-Path $Directory 'memory.csv'
$writer = New-Object System.IO.StreamWriter($out, $false, (New-Object System.Text.UTF8Encoding($false)))
$writer.AutoFlush = $true
$header = 'epoch_ms,phase,pid,pb,ws,peak_pb,peak_ws,cpu_ms,read_bytes,write_bytes,tree_pb,tree_ws,tree_count'
if ($LiveTree) { $header += ',main_threads' }
$writer.WriteLine($header)
$treeIds = @($ProcessId)
$treeUpdated = [datetime]::MinValue
$phase = 'startup'
$processHandle = [HibernateSample]::OpenProcess(0x410, $false, $ProcessId)
if ($processHandle -eq [IntPtr]::Zero) { throw ('OpenProcess failed: ' + [Runtime.InteropServices.Marshal]::GetLastWin32Error()) }
try {
    while (-not (Test-Path (Join-Path $Directory 'sample.stop'))) {
        try { $process = Get-Process -Id $ProcessId -ErrorAction Stop } catch { break }
        $process.Refresh()
        if (!$LiveTree -and ([datetime]::UtcNow - $treeUpdated).TotalSeconds -ge 1) {
            $all = @(Get-CimInstance Win32_Process | Select-Object ProcessId, ParentProcessId)
            $treeIds = @($ProcessId)
            do {
                $added = @($all | Where-Object { $treeIds -contains [int]$_.ParentProcessId -and $treeIds -notcontains [int]$_.ProcessId } | ForEach-Object { [int]$_.ProcessId })
                $treeIds += $added
            } while ($added.Count -gt 0)
            $treeUpdated = [datetime]::UtcNow
        }
        $memory = New-Object HibernateSample+Memory
        $memory.cb = [Runtime.InteropServices.Marshal]::SizeOf($memory)
        $io = New-Object HibernateSample+Io
        if (-not [HibernateSample]::GetProcessMemoryInfo($processHandle, [ref]$memory, $memory.cb)) { throw 'GetProcessMemoryInfo failed' }
        if (-not [HibernateSample]::GetProcessIoCounters($processHandle, [ref]$io)) { throw 'GetProcessIoCounters failed' }
        $treePb = [long]0
        $treeWs = [long]0
        $treeCount = 0
        if ($LiveTree) {
            $tree = [HibernateSample]::ProcessTree($process)
            $treePb = $tree.pb
            $treeWs = $tree.ws
            $treeCount = $tree.count
        } else {
            foreach ($treeId in $treeIds) {
                try {
                    $child = Get-Process -Id $treeId -ErrorAction Stop
                    $treePb += $child.PrivateMemorySize64
                    $treeWs += $child.WorkingSet64
                    $treeCount++
                    $child.Dispose()
                } catch {}
            }
        }
        $phasePath = Join-Path $Directory 'phase.txt'
        try {
            if (Test-Path $phasePath) { $phase = [IO.File]::ReadAllText($phasePath).Trim() }
        } catch [System.IO.IOException] {}
        $epoch = [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds()
        $line = '{0},{1},{2},{3},{4},{5},{6},{7},{8},{9},{10},{11},{12}' -f $epoch, $phase, $ProcessId, $memory.privateBytes.ToUInt64(), $memory.workingSet.ToUInt64(), $memory.peakPagefile.ToUInt64(), $memory.peakWorkingSet.ToUInt64(), [long]$process.TotalProcessorTime.TotalMilliseconds, $io.readBytes, $io.writeBytes, $treePb, $treeWs, $treeCount
        if ($LiveTree) { $line += ',' + $tree.rootThreads }
        $writer.WriteLine($line)
        $process.Dispose()
        Start-Sleep -Milliseconds $IntervalMs
    }
} finally {
    $writer.Dispose()
    [void][HibernateSample]::CloseHandle($processHandle)
}
