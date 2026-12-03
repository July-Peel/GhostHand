//go:build !android && (!linux || !android_agent)

package main

func runAndroidHelperCommand(_ []string) (bool, error) { return false, nil }
