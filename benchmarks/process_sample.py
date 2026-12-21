"""Read CPU time and count threads of the two benchmark children only."""
import ctypes
import os
from pathlib import Path
from contextlib import contextmanager


@contextmanager
def cpu_clock(pid):
    """Keep a Windows query handle valid through child exit."""
    from ctypes import wintypes as w
    kernel = ctypes.WinDLL("kernel32", use_last_error=True)
    kernel.OpenProcess.restype = w.HANDLE
    process = w.HANDLE(kernel.OpenProcess(0x1000, False, pid))
    if not process:
        raise ctypes.WinError(ctypes.get_last_error())

    def seconds():
        times = [ctypes.c_ulonglong() for _ in range(4)]
        if not kernel.GetProcessTimes(process, *(ctypes.byref(t) for t in times)):
            raise ctypes.WinError(ctypes.get_last_error())
        return (times[2].value + times[3].value) / 1e7

    try:
        yield seconds
    finally:
        kernel.CloseHandle(process)


def snapshot(pids):
    if os.name == "nt":
        return windows(pids)
    if Path("/proc/self/stat").exists():
        result = {}
        for pid in pids:
            fields = Path(f"/proc/{pid}/stat").read_text().rsplit(")", 1)[1].split()
            result[pid] = ((int(fields[11]) + int(fields[12])) / os.sysconf("SC_CLK_TCK"),
                           int(fields[17]))
        return result
    return {}


def windows(pids):
    from ctypes import wintypes as w

    class Entry(ctypes.Structure):
        _fields_ = [(name, w.DWORD) for name in
                    ("size", "usage", "tid", "owner", "base", "delta", "flags")]

    kernel = ctypes.WinDLL("kernel32", use_last_error=True)
    kernel.CreateToolhelp32Snapshot.restype = w.HANDLE
    kernel.OpenProcess.restype = w.HANDLE
    handle = w.HANDLE(kernel.CreateToolhelp32Snapshot(4, 0))  # TH32CS_SNAPTHREAD
    counts = dict.fromkeys(pids, 0)
    try:
        item = Entry(ctypes.sizeof(Entry))
        if not kernel.Thread32First(handle, ctypes.byref(item)):
            raise ctypes.WinError(ctypes.get_last_error())
        while True:
            if item.owner in counts:
                counts[item.owner] += 1
            if not kernel.Thread32Next(handle, ctypes.byref(item)):
                break
    finally:
        kernel.CloseHandle(handle)
    result = {}
    for pid in pids:
        with cpu_clock(pid) as seconds:
            result[pid] = (seconds(), counts[pid])
    return result
