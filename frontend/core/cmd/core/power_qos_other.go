//go:build !windows && !linux

package main

func newPowerQoS() func(bool) { return nil }
