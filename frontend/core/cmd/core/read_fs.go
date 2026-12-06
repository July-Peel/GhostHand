//go:build windows || linux

package main

import (
	"bufio"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"os"
	"strings"
)

const maxFSReadBytes = 180 << 10

func readTextFile(ctx context.Context, path string, offset, maxLines int) (json.RawMessage, error) {
	if err := ctx.Err(); err != nil {
		return nil, err
	}
	file, err := os.Open(path)
	if err != nil {
		return nil, fmt.Errorf("打开文件失败: %w", err)
	}
	defer file.Close()
	stopClose := context.AfterFunc(ctx, func() { _ = file.Close() })
	defer stopClose()

	return readText(ctx, file, path, offset, maxLines)
}

func readText(ctx context.Context, input io.Reader, path string, offset, maxLines int) (json.RawMessage, error) {
	offset = max(1, offset)
	if maxLines <= 0 {
		maxLines = 500
	}
	reader := bufio.NewReaderSize(input, 16<<10)
	var out strings.Builder
	var line []byte
	total, returned := 0, 0
	truncated, inLine := false, false
	for {
		if err := ctx.Err(); err != nil {
			return nil, err
		}
		if returned >= maxLines || out.Len() >= maxFSReadBytes {
			if reader.Buffered() > 0 {
				truncated = true
				break
			}
			var probe [1]byte
			_, err := io.ReadFull(input, probe[:])
			if cancelled := ctx.Err(); cancelled != nil {
				return nil, cancelled
			}
			if err != nil && !errors.Is(err, io.EOF) {
				return nil, fmt.Errorf("读取文件失败: %w", err)
			}
			truncated = err == nil
			break
		}
		part, err := reader.ReadSlice('\n')
		if cancelled := ctx.Err(); cancelled != nil {
			return nil, cancelled
		}
		inLine = inLine || len(part) > 0
		if total >= offset-1 {
			if len(line)+len(part) > maxFSReadBytes-out.Len() {
				truncated = true
				break
			}
			line = append(line, part...)
		}
		if errors.Is(err, bufio.ErrBufferFull) {
			continue
		}
		if err != nil && !errors.Is(err, io.EOF) {
			return nil, fmt.Errorf("读取文件失败: %w", err)
		}
		if inLine {
			inLine = false
			total++
			if total >= offset {
				text := strings.ToValidUTF8(string(line), "\uFFFD")
				if len(text) > maxFSReadBytes-out.Len() {
					truncated = true
					break
				}
				out.WriteString(text)
				returned++
				line = line[:0]
			}
		}
		if errors.Is(err, io.EOF) {
			break
		}
	}
	if err := ctx.Err(); err != nil {
		return nil, err
	}
	result := map[string]any{
		"path": path, "content": out.String(), "offset_line": offset,
		"lines_returned": returned, "total_lines": total, "truncated": truncated,
	}
	if truncated {
		result["total_lines_estimated"] = true
	}
	return json.Marshal(result)
}
