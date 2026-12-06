//go:build android || (linux && android_agent)

package main

import (
	"bytes"
	"context"
	"encoding/binary"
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
	state := androidDesktop(ctx)
	p.set(state, "")
	if state == "screen_off" || (!allowLocked && state == "locked") {
		return nil, nil, taskFailure{proto.ErrDesktopLocked, errors.New("E_DESKTOP_LOCKED")}
	}
	if args.Monitor != nil && *args.Monitor != 0 {
		return nil, nil, errors.New("Android 仅支持主屏幕")
	}
	var observed androidObservation
	link := p.helperLink()
	if (args.Annotate || args.WindowOnly || args.WindowID != "") && link != nil && link.supportsMCP() {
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
	if link := p.helperLink(); link != nil {
		defer link.send(0, "overlay.finish_capture", proto.TaskRef{TaskID: task}, nil)
		prepare, cancel := context.WithTimeout(ctx, 2*time.Second)
		_, err := p.callHelperLink(prepare, link, task, "overlay.prepare_capture", proto.TaskRef{TaskID: task})
		cancel()
		if err != nil {
			return nil, nil, err
		}
	}
	img, err := readAndroidScreenshot(ctx)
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
	if err := scaleAndroidScreenshot(ctx, canvas, img, bounds); err != nil {
		return nil, nil, err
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
	const targetBytes = 350 << 10
	var out bytes.Buffer
	quality := 78
	if size.X*size.Y > 1_000_000 {
		quality = 74
	}
	for attempt := 0; attempt < 3; attempt++ {
		if err := ctx.Err(); err != nil {
			return nil, nil, err
		}
		out.Reset()
		if err := jpeg.Encode(&out, canvas, &jpeg.Options{Quality: quality}); err != nil {
			return nil, nil, err
		}
		if out.Len() <= targetBytes || quality == 40 {
			break
		}
		quality = max(40, min(quality-6, quality*targetBytes/out.Len()))
	}
	if out.Len() > proto.MaxScreenshotSize {
		return nil, nil, errors.New("Android JPEG exceeds limit")
	}
	data, err := json.Marshal(observed)
	return out.Bytes(), data, err
}

func readAndroidScreenshot(ctx context.Context) (image.Image, error) {
	read := func(args ...string) ([]byte, error) {
		capture, cancel := context.WithTimeout(ctx, 2400*time.Millisecond)
		defer cancel()
		cmd := exec.CommandContext(capture, "/system/bin/screencap", args...)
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
	if raw, err := read(); err == nil {
		if img := decodeAndroidRawScreenshot(raw); img != nil {
			return img, nil
		}
	}
	if err := ctx.Err(); err != nil {
		return nil, err
	}
	raw, err := read("-p")
	if err != nil {
		return nil, err
	}
	config, err := png.DecodeConfig(bytes.NewReader(raw))
	if err != nil || config.Width <= 0 || config.Height <= 0 || int64(config.Width)*int64(config.Height) > 24<<20 {
		return nil, errors.New("invalid Android screencap")
	}
	return png.Decode(bytes.NewReader(raw))
}

func decodeAndroidRawScreenshot(raw []byte) image.Image {
	if len(raw) < 12 {
		return nil
	}
	width := uint64(binary.LittleEndian.Uint32(raw[0:4]))
	height := uint64(binary.LittleEndian.Uint32(raw[4:8]))
	format := binary.LittleEndian.Uint32(raw[8:12])
	if width == 0 || height == 0 || width*height > 24<<20 || (format != 1 && format != 2) {
		return nil
	}
	header := len(raw) - int(width*height*4)
	if header != 12 && header != 16 {
		return nil
	}
	pixels := raw[header:]
	if format == 2 { // RGBX_8888
		for i := 3; i < len(pixels); i += 4 {
			pixels[i] = 255
		}
	}
	return &image.RGBA{Pix: pixels, Stride: int(width) * 4, Rect: image.Rect(0, 0, int(width), int(height))}
}

func scaleAndroidScreenshot(ctx context.Context, canvas *image.RGBA, img image.Image, crop image.Rectangle) error {
	width, height := canvas.Bounds().Dx(), canvas.Bounds().Dy()
	var pix []byte
	var stride int
	var straightAlpha bool
	switch src := img.(type) {
	case *image.RGBA:
		pix, stride = src.Pix[src.PixOffset(crop.Min.X, crop.Min.Y):], src.Stride
	case *image.NRGBA:
		pix, stride = src.Pix[src.PixOffset(crop.Min.X, crop.Min.Y):], src.Stride
		straightAlpha = true
	}
	columns := make([]int, width)
	for x := range columns {
		columns[x] = x * crop.Dx() / width
	}
	for y := 0; y < height; y++ {
		if err := ctx.Err(); err != nil {
			return err
		}
		sourceY := y * crop.Dy() / height
		if pix == nil {
			for x, sourceX := range columns {
				canvas.Set(x, y, img.At(crop.Min.X+sourceX, crop.Min.Y+sourceY))
			}
			continue
		}
		row := pix[sourceY*stride:]
		dst := canvas.Pix[y*canvas.Stride:]
		if !straightAlpha && crop.Dx() == width {
			copy(dst[:width*4], row[:width*4])
			continue
		}
		for x, sourceX := range columns {
			from, to := sourceX*4, x*4
			copy(dst[to:to+4], row[from:from+4])
			if straightAlpha && row[from+3] != 255 {
				alpha := uint32(row[from+3])
				for c := 0; c < 3; c++ {
					dst[to+c] = byte(uint32(row[from+c]) * 0x101 * alpha / 255 >> 8)
				}
			}
		}
	}
	return nil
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
