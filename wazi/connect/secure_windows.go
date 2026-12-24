package main

import (
	"errors"
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
	"syscall"
	"unsafe"
)

type blob struct {
	n uint32
	p *byte
}

func protect(data []byte, decrypt bool) ([]byte, error) {
	if len(data) == 0 {
		return nil, errors.New("empty credential store")
	}
	fn := "CryptProtectData"
	if decrypt {
		fn = "CryptUnprotectData"
	}
	in := blob{uint32(len(data)), &data[0]}
	var out blob
	ok, _, e := syscall.NewLazyDLL("crypt32.dll").NewProc(fn).Call(uintptr(unsafe.Pointer(&in)), 0, 0, 0, 0, 1, uintptr(unsafe.Pointer(&out)))
	runtime.KeepAlive(data)
	if ok == 0 {
		return nil, e
	}
	defer syscall.NewLazyDLL("kernel32.dll").NewProc("LocalFree").Call(uintptr(unsafe.Pointer(out.p)))
	return append([]byte(nil), unsafe.Slice(out.p, out.n)...), nil
}
func browse(u string) error {
	// Use the OS URL handler directly, never construct a shell command.
	verb, _ := syscall.UTF16PtrFromString("open")
	url, e := syscall.UTF16PtrFromString(u)
	if e != nil {
		return e
	}
	n, _, _ := syscall.NewLazyDLL("shell32.dll").NewProc("ShellExecuteW").Call(0, uintptr(unsafe.Pointer(verb)), uintptr(unsafe.Pointer(url)), 0, 0, 1)
	if n <= 32 {
		return errors.New("Windows could not open your browser")
	}
	return nil
}
func notice(title, msg string, ask bool) bool {
	t, _ := syscall.UTF16PtrFromString(title)
	s, _ := syscall.UTF16PtrFromString(msg)
	flags := uintptr(0x40000 | 0x40)
	if ask {
		flags = 0x40000 | 0x100 | 4 | 0x30
	}
	v, _, _ := syscall.NewLazyDLL("user32.dll").NewProc("MessageBoxW").Call(0, uintptr(unsafe.Pointer(s)), uintptr(unsafe.Pointer(t)), flags)
	return v == 6
}
func hide(c *exec.Cmd) {
	c.SysProcAttr = &syscall.SysProcAttr{HideWindow: true, CreationFlags: 0x08000000}
}
func configRoot() string { return filepath.Join(os.Getenv("LOCALAPPDATA"), "Wazi Code", "Connect") }
