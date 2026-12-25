"""Runs a program on Windows and reports the most memory it ever used.

The program runs inside a job object, so every process it starts is counted.
Windows itself records the peaks, so short spikes are not missed the way they
are when watching Task Manager.

Three totals are reported:

shown     what Task Manager's Memory column showed, sampled every 5 ms
at most   what it can have shown at any moment. The column counts memory that is
          private and in RAM, so for each process it is never more than the
          recorded peak of either. Programs that ran at the same time are
          added up as if they had peaked together
reserved  what the programs asked for, including memory they never touched

    python scripts/measure-memory.py [--limit MB] [--isolated] program [argument ...]

--limit     fail when "at most" is above this many MB
--isolated  use empty settings, cache and music folders instead of your own
"""

import argparse
import ctypes as c
import os
import subprocess
import sys
import tempfile
import time
from ctypes import wintypes as w

kernel = c.WinDLL("kernel32", use_last_error=True)
MB = 1024 * 1024


class Accounting(c.Structure):
    _fields_ = [("times", w.LARGE_INTEGER * 4), ("faults", w.DWORD), ("total", w.DWORD),
                ("active", w.DWORD), ("terminated", w.DWORD)]


class Basic(c.Structure):
    _fields_ = [("process_time", w.LARGE_INTEGER), ("job_time", w.LARGE_INTEGER), ("flags", w.DWORD),
                ("min_ws", c.c_size_t), ("max_ws", c.c_size_t), ("active", w.DWORD),
                ("affinity", c.c_size_t), ("priority", w.DWORD), ("scheduling", w.DWORD)]


class Extended(c.Structure):
    _fields_ = [("basic", Basic), ("io", c.c_ulonglong * 6), ("process_limit", c.c_size_t),
                ("job_limit", c.c_size_t), ("peak_process", c.c_size_t), ("peak_job", c.c_size_t)]


class Memory(c.Structure):
    _fields_ = [("size", w.DWORD), ("faults", w.DWORD)] + [
        (name, c.c_size_t) for name in ("peak_ws", "ws", "peak_paged", "paged", "peak_nonpaged",
                                        "nonpaged", "commit", "peak_commit", "private", "private_ws",
                                        "shared")]


class Members(c.Structure):
    _fields_ = [("assigned", w.DWORD), ("listed", w.DWORD), ("ids", c.c_size_t * 64)]


for name, arguments, result in [
    ("CreateJobObjectW", [w.LPVOID, w.LPCWSTR], w.HANDLE),
    ("AssignProcessToJobObject", [w.HANDLE, w.HANDLE], w.BOOL),
    ("QueryInformationJobObject", [w.HANDLE, c.c_int, w.LPVOID, w.DWORD, w.LPVOID], w.BOOL),
    ("K32GetProcessMemoryInfo", [w.HANDLE, w.LPVOID, w.DWORD], w.BOOL),
    ("OpenProcess", [w.DWORD, w.BOOL, w.DWORD], w.HANDLE),
    ("GetProcessTimes", [w.HANDLE] + [c.POINTER(c.c_ulonglong)] * 4, w.BOOL),
]:
    function = getattr(kernel, name)
    function.argtypes, function.restype = arguments, result


def check(result):
    if not result:
        raise c.WinError(c.get_last_error())
    return result


def query(job, kind, value):
    check(kernel.QueryInformationJobObject(job, kind, c.byref(value), c.sizeof(value), None))
    return value


def memory(handle):
    value = Memory(size=c.sizeof(Memory))
    check(kernel.K32GetProcessMemoryInfo(handle, c.byref(value), c.sizeof(value)))
    return value


def lifetime(handle):
    times = [c.c_ulonglong() for _ in range(4)]
    check(kernel.GetProcessTimes(handle, *map(c.byref, times)))
    return times[0].value, times[1].value


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--limit", type=float)
    parser.add_argument("--isolated", action="store_true")
    parser.add_argument("command", nargs=argparse.REMAINDER)
    options = parser.parse_args()
    with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as folder:
        environment = dict(os.environ)
        if options.isolated:
            for name in ("APPDATA", "LOCALAPPDATA", "MTUI_MUSIC_DIR"):
                environment[name] = os.path.join(folder, name)
                os.mkdir(environment[name])
        job = check(kernel.CreateJobObjectW(None, None))
        # Suspended until it is in the job, so nothing escapes the count.
        process = subprocess.Popen(options.command, env=environment, creationflags=0x4)
        handle = w.HANDLE(int(process._handle))
        check(kernel.AssignProcessToJobObject(job, handle))
        c.WinDLL("ntdll").NtResumeProcess(handle)
        # An open handle keeps the recorded peaks readable after a process ends.
        handles, shown = {process.pid: handle}, 0
        while process.poll() is None:
            members = query(job, 3, Members())
            now = set(members.ids[: members.listed])
            for one in now - handles.keys():
                if opened := kernel.OpenProcess(0x1000, False, one):
                    handles[one] = w.HANDLE(opened)
            shown = max(shown, sum(memory(handles[one]).private_ws for one in now & handles.keys()))
            time.sleep(0.005)
        status = process.returncode
        ran = [(*lifetime(one), min(memory(one).peak_ws, memory(one).peak_commit)) for one in handles.values()]
        # The total can only be highest at a moment when some program starts.
        most = max(sum(size for begin, end, size in ran if begin <= start < end) for start, _, _ in ran) / MB
        reserved = query(job, 9, Extended()).peak_job / MB
        started = query(job, 1, Accounting()).total - 1
    own = memory(handle)
    print(f"shown:    {shown / MB:.1f} MB")
    print(f"at most:  {most:.1f} MB, of which the program itself {ran[0][2] / MB:.1f} MB")
    print(f"reserved: {reserved:.1f} MB")
    print(f"in RAM, the program itself, with system files shared by all programs: {own.peak_ws / MB:.1f} MB")
    print(f"other programs started: {started}, measured: {len(handles) - 1}")
    if status:
        sys.exit(f"the program failed with status {status}")
    if started != len(handles) - 1:
        sys.exit("a program ended before it could be measured")
    if options.limit and most > options.limit:
        sys.exit(f"above the limit of {options.limit:g} MB")


if __name__ == "__main__":
    main()
