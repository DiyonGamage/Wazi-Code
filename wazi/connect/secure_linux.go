// Linux development checks use disposable data. Production packaging targets Windows.
package main

import (
	"errors"
	"fmt"
	"os"
	"os/exec"
)

func protect(b []byte, dec bool) ([]byte, error) {
	if os.Getenv("WAZI_LOCAL_CHECK") != "1" {
		return nil, errors.New("Windows credential storage required")
	}
	return b, nil
}
func browse(u string) error           { fmt.Println(u); return nil }
func notice(t, m string, a bool) bool { fmt.Fprintln(os.Stderr, t, m); return false }
func hide(*exec.Cmd)                  {}
func configRoot() string              { return os.Getenv("WAZI_CHECK_ROOT") }
