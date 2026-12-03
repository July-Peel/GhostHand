//go:build android || (linux && android_agent)

package main

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"image"
	"image/color"
	"image/draw"
	"image/jpeg"
	"image/png"
	"os/exec"
	"strconv"
	"time"

	"ghosthand/proto"
)

type androidMark struct {
	ID     int    `json:"id"`
	Bounds [4]int `json:"bounds"`
}

type androidObservation struct {
	WindowID     string        `json:"window_id,omitempty"`
	WindowTitle  string        `json:"window_title,omitempty"`
	ActiveApp    string        `json:"active_app,omitempty"`
	WindowBounds [4]int        `json:"window_bounds"`
	Elements     []androidMark `json:"elements,omitempty"`
	ScreenSize   [2]int        `json:"screen_size"`
	ScreenOrigin [2]int        `json:"screen_origin"`
	ImageSize    [2]int        `json:"image_size"`
	ImageOrigin  [2]int        `json:"image_origin"`
	Blank        bool          `json:"blank_screen"`
	Detail       string        `json:"detail,omitempty"`
}

func (p *host) capture(ctx context.Context, task string) ([]byte, error) {
	p.androidMaintenance.RLock()
	defer p.androidMaintenance.RUnlock()
	content, _, err := p.captureAndroid(ctx, task, proto.GUIArgs{}, 1600, true)
	return content, err
}

func (p *host) captureAndroid(ctx context.Context, task string, args proto.GUIArgs, maxSide int, allowLocked bool) ([]byte, json.RawMessage, error) {
	p.captureMu.Lock()
	defer p.captureMu.Unlock()
	refreshPlatformState(ctx, p)
	state := p.snapshot().DesktopState
	if state == "screen_off" || (!allowLocked && state == "locked") {
		return nil, nil, taskFailure{proto.ErrDesktopLocked, errors.New("E_DESKTOP_LOCKED")}
	}
	if args.Monitor != nil && *args.Monitor != 0 {
		return nil, nil, errors.New("Android 仅支持主屏幕")
	}
	var observed androidObservation
	link := p.helperLink()
	if (args.Annotate || args.WindowOnly || args.WindowID != "") && link != nil && link.mcp {
		arguments, _ := json.Marshal(proto.GUIArgs{WindowID: args.WindowID})
		call := proto.MCPCall{TaskID: task, Tool: proto.ToolInspect, Arguments: arguments}
		reply, err := p.callHelper(ctx, task, "mcp.call", call)
		if err != nil {
			return nil, nil, err
		}
		if err := json.Unmarshal(reply.Data, &observed); err != nil {
			return nil, nil, err
		}
	} else if args.WindowOnly || args.WindowID != "" {
		return nil, nil, errors.New("选择窗口需要启用 Android 无障碍执行器")
	}
	read := func() ([]byte, error) {
		if link := p.helperLink(); link != nil {
			defer link.send(0, "overlay.finish_capture", proto.TaskRef{TaskID: task}, nil)
			prepare, cancel := context.WithTimeout(ctx, 2*time.Second)
			_, err := p.callHelperLink(prepare, link, task, "overlay.prepare_capture", proto.TaskRef{TaskID: task})
			cancel()
			if err != nil {
				return nil, err
			}
		}
		capture, cancel := context.WithTimeout(ctx, 2400*time.Millisecond)
		defer cancel()
		cmd := exec.CommandContext(capture, "/system/bin/screencap", "-p")
		output := cappedBuffer{limit: 32 << 20}
		cmd.Stdout = &output
		if err := cmd.Run(); err != nil {
			return nil, err
		}
		if output.truncated {
			return nil, errors.New("Android screenshot too large")
		}
		return output.buf.Bytes(), nil
	}
	raw, err := read()
	if err != nil {
		return nil, nil, err
	}
	config, err := png.DecodeConfig(bytes.NewReader(raw))
	if err != nil || config.Width <= 0 || config.Height <= 0 || int64(config.Width)*int64(config.Height) > 24<<20 {
		return nil, nil, errors.New("invalid Android screencap")
	}
	img, err := png.Decode(bytes.NewReader(raw))
	if err != nil {
		return nil, nil, err
	}
	bounds := img.Bounds()
	if observed.ScreenSize != [2]int{} && observed.ScreenSize != [2]int{bounds.Dx(), bounds.Dy()} {
		return nil, nil, errors.New("E_UI_INSPECT_AGAIN")
	}
	observed.ScreenSize = [2]int{bounds.Dx(), bounds.Dy()}
	observed.Blank = androidImageBlank(img, bounds)
	if observed.Blank {
		observed.Detail = "截图为黑屏，可能处于系统受保护页面"
	}
	if observed.WindowBounds == [4]int{} {
		observed.WindowBounds = [4]int{0, 0, bounds.Dx(), bounds.Dy()}
	}
	if args.WindowOnly {
		bounds = bounds.Intersect(markBounds(observed.WindowBounds))
		if bounds.Empty() {
			return nil, nil, errors.New("窗口不在主屏幕内")
		}
	}
	observed.ImageOrigin = [2]int{bounds.Min.X, bounds.Min.Y}
	scale := min(1.0, float64(maxSide)/float64(max(bounds.Dx(), bounds.Dy())))
	size := image.Pt(max(1, int(float64(bounds.Dx())*scale)), max(1, int(float64(bounds.Dy())*scale)))
	canvas := image.NewRGBA(image.Rectangle{Max: size})
	for y := 0; y < size.Y; y++ {
		if err := ctx.Err(); err != nil {
			return nil, nil, err
		}
		for x := 0; x < size.X; x++ {
			canvas.Set(x, y, img.At(bounds.Min.X+x*bounds.Dx()/size.X, bounds.Min.Y+y*bounds.Dy()/size.Y))
		}
	}
	if args.Annotate && !observed.Blank {
		for _, mark := range observed.Elements {
			rect := markBounds(mark.Bounds).Intersect(bounds)
			if rect.Empty() {
				continue
			}
			rect = rect.Sub(bounds.Min)
			rect = image.Rect(rect.Min.X*size.X/bounds.Dx(), rect.Min.Y*size.Y/bounds.Dy(), rect.Max.X*size.X/bounds.Dx(), rect.Max.Y*size.Y/bounds.Dy())
			drawAndroidMark(canvas, rect, mark.ID)
		}
	} else {
		observed.Elements = nil
	}
	observed.ImageSize = [2]int{size.X, size.Y}
	var out bytes.Buffer
	for _, quality := range []int{82, 75, 65, 56, 45} {
		out.Reset()
		if err := jpeg.Encode(&out, canvas, &jpeg.Options{Quality: quality}); err != nil {
			return nil, nil, err
		}
		if out.Len() <= 350<<10 {
			break
		}
	}
	if out.Len() > proto.MaxScreenshotSize {
		return nil, nil, errors.New("Android JPEG exceeds limit")
	}
	data, err := json.Marshal(observed)
	return out.Bytes(), data, err
}

func markBounds(bounds [4]int) image.Rectangle {
	return image.Rect(bounds[0], bounds[1], bounds[0]+bounds[2], bounds[1]+bounds[3])
}

func androidImageBlank(img image.Image, bounds image.Rectangle) bool {
	for y := bounds.Min.Y; y < bounds.Max.Y; y += max(1, bounds.Dy()/64) {
		for x := bounds.Min.X; x < bounds.Max.X; x += max(1, bounds.Dx()/64) {
			r, g, b, _ := img.At(x, y).RGBA()
			if max(r, g, b) > 2048 {
				return false
			}
		}
	}
	return true
}

var androidMarkDigits = [...]uint16{
	0b111101101101111, 0b010110010010111, 0b111001111100111, 0b111001111001111, 0b101101111001001,
	0b111100111001111, 0b111100111101111, 0b111001001001001, 0b111101111101111, 0b111101111001111,
}

func drawAndroidMark(canvas *image.RGBA, rect image.Rectangle, id int) {
	orange := image.NewUniform(color.RGBA{224, 70, 20, 255})
	paint := func(r image.Rectangle, c *image.Uniform) {
		draw.Draw(canvas, r.Intersect(canvas.Bounds()), c, image.Point{}, draw.Src)
	}
	x, y := rect.Min.X, rect.Min.Y
	paint(image.Rect(x, y, rect.Max.X, y+2), orange)
	paint(image.Rect(x, rect.Max.Y-2, rect.Max.X, rect.Max.Y), orange)
	paint(image.Rect(x, y, x+2, rect.Max.Y), orange)
	paint(image.Rect(rect.Max.X-2, y, rect.Max.X, rect.Max.Y), orange)
	digits := strconv.Itoa(id)
	if id <= 0 {
		return
	}
	x = max(0, min(x, canvas.Bounds().Max.X-len(digits)*8-4))
	y = max(0, min(y, canvas.Bounds().Max.Y-14))
	paint(image.Rect(x, y, x+len(digits)*8+4, y+14), orange)
	white := image.NewUniform(color.White)
	for i, digit := range digits {
		bits := androidMarkDigits[digit-'0']
		for row := 0; row < 5; row++ {
			for col := 0; col < 3; col++ {
				if bits&(1<<(14-row*3-col)) != 0 {
					px, py := x+2+i*8+col*2, y+2+row*2
					paint(image.Rect(px, py, px+2, py+2), white)
				}
			}
		}
	}
}
