package musicsource

import (
	"bytes"
	"compress/gzip"
	"compress/zlib"
	"crypto/aes"
	"crypto/cipher"
	"crypto/md5"
	"crypto/rand"
	"crypto/rsa"
	"crypto/x509"
	"encoding/base64"
	"encoding/hex"
	"encoding/pem"
	"errors"
	"io"
	"math/big"
	"strings"
	"unicode/utf8"

	"github.com/dop251/goja"
)

func (s *Sandbox) uint8(raw []byte) *goja.Object {
	ctor := s.vm.Get("Uint8Array")
	obj, err := s.vm.New(ctor, s.vm.ToValue(s.vm.NewArrayBuffer(raw)))
	if err != nil {
		panic(err)
	}
	return obj
}

func (s *Sandbox) asBytes(v goja.Value) []byte {
	switch value := v.Export().(type) {
	case string:
		return []byte(value)
	case []byte:
		return value
	case goja.ArrayBuffer:
		return value.Bytes()
	}
	var result []byte
	if err := s.vm.ExportTo(v, &result); err != nil {
		panic(s.vm.NewTypeError("expected bytes"))
	}
	return result
}

func (s *Sandbox) decode(v, encoding string) (*goja.Object, error) {
	var b []byte
	var err error
	if len(v) > MaxResponse*2 {
		return nil, errors.New("input exceeds buffer limit")
	}
	switch strings.ToLower(encoding) {
	case "utf8", "utf-8", "":
		b = []byte(v)
	case "hex":
		b, err = hex.DecodeString(v)
	case "base64", "base64url":
		v = strings.NewReplacer(" ", "", "\t", "", "\r", "", "\n", "", "-", "+", "_", "/").Replace(v)
		b, err = base64.RawStdEncoding.DecodeString(strings.TrimRight(v, "="))
	case "binary", "latin1", "ascii":
		for _, c := range v {
			b = append(b, byte(c))
		}
	default:
		return nil, errors.New("unsupported buffer encoding")
	}
	if err != nil {
		return nil, err
	}
	return s.uint8(b), nil
}

func (s *Sandbox) encode(v goja.Value, encoding string) (string, error) {
	b := s.asBytes(v)
	switch strings.ToLower(encoding) {
	case "utf8", "utf-8", "":
		return strings.ToValidUTF8(string(b), string(utf8.RuneError)), nil
	case "hex":
		return hex.EncodeToString(b), nil
	case "base64":
		return base64.StdEncoding.EncodeToString(b), nil
	case "base64url":
		return base64.RawURLEncoding.EncodeToString(b), nil
	case "binary", "latin1", "ascii":
		var out strings.Builder
		for _, c := range b {
			out.WriteRune(rune(c))
		}
		return out.String(), nil
	}
	return "", errors.New("unsupported buffer encoding")
}

func (s *Sandbox) md5(v goja.Value) string {
	h := md5.Sum(s.asBytes(v))
	return hex.EncodeToString(h[:])
}

func (s *Sandbox) random(size int) (*goja.Object, error) {
	if size < 0 || size > MaxResponse {
		return nil, errors.New("invalid random size")
	}
	b := make([]byte, size)
	if _, err := rand.Read(b); err != nil {
		return nil, err
	}
	return s.uint8(b), nil
}

func (s *Sandbox) aes(call goja.FunctionCall) goja.Value {
	data, mode, key := s.asBytes(call.Argument(0)), strings.ToLower(call.Argument(1).String()), s.asBytes(call.Argument(2))
	block, err := aes.NewCipher(key)
	if err != nil {
		panic(s.vm.NewGoError(err))
	}
	iv := make([]byte, aes.BlockSize)
	if v := call.Argument(3); !goja.IsUndefined(v) && !goja.IsNull(v) {
		iv = s.asBytes(v)
	}
	if len(data) > MaxResponse || (!strings.HasSuffix(mode, "ecb") && len(iv) != aes.BlockSize) {
		panic(s.vm.NewTypeError("invalid AES input"))
	}
	var out []byte
	switch {
	case strings.HasSuffix(mode, "ctr"):
		out = make([]byte, len(data))
		cipher.NewCTR(block, iv).XORKeyStream(out, data)
	case strings.HasSuffix(mode, "cfb"):
		out = make([]byte, len(data))
		cipher.NewCFBEncrypter(block, iv).XORKeyStream(out, data)
	case strings.HasSuffix(mode, "ofb"):
		out = make([]byte, len(data))
		cipher.NewOFB(block, iv).XORKeyStream(out, data)
	case strings.HasSuffix(mode, "cbc") || strings.HasSuffix(mode, "ecb"):
		pad := aes.BlockSize - len(data)%aes.BlockSize
		out = make([]byte, len(data)+pad)
		copy(out, data)
		for i := len(data); i < len(out); i++ {
			out[i] = byte(pad)
		}
		if strings.HasSuffix(mode, "cbc") {
			cipher.NewCBCEncrypter(block, iv).CryptBlocks(out, out)
		} else {
			for i := 0; i < len(out); i += aes.BlockSize {
				block.Encrypt(out[i:i+aes.BlockSize], out[i:i+aes.BlockSize])
			}
		}
	default:
		panic(s.vm.NewTypeError("unsupported AES mode"))
	}
	return s.uint8(out)
}

func (s *Sandbox) rsa(value goja.Value, key string) (*goja.Object, error) {
	block, _ := pem.Decode([]byte(key))
	if block == nil {
		return nil, errors.New("invalid RSA PEM")
	}
	parsed, err := x509.ParsePKIXPublicKey(block.Bytes)
	pub, ok := parsed.(*rsa.PublicKey)
	if err != nil || !ok {
		pub, err = x509.ParsePKCS1PublicKey(block.Bytes)
	}
	if err != nil {
		return nil, err
	}
	if pub.N.BitLen() > 4096 {
		return nil, errors.New("RSA key exceeds 4096 bits")
	}
	// LX uses public RSA with zero-padding to the modulus size.
	input := s.asBytes(value)
	if len(input) > pub.Size() {
		return nil, errors.New("RSA message exceeds key size")
	}
	message := new(big.Int).SetBytes(input)
	if message.Cmp(pub.N) >= 0 {
		return nil, errors.New("RSA message exceeds modulus")
	}
	result := new(big.Int).Exp(message, big.NewInt(int64(pub.E)), pub.N)
	return s.uint8(result.FillBytes(make([]byte, pub.Size()))), nil
}

func (s *Sandbox) zlib(value goja.Value, deflate bool) (*goja.Object, error) {
	b := s.asBytes(value)
	if len(b) > MaxResponse {
		return nil, errors.New("input exceeds compression limit")
	}
	if deflate {
		var out bytes.Buffer
		writer := zlib.NewWriter(&out)
		if _, err := writer.Write(b); err != nil {
			return nil, err
		}
		if err := writer.Close(); err != nil {
			return nil, err
		}
		return s.uint8(out.Bytes()), nil
	}
	var reader io.ReadCloser
	var err error
	if bytes.HasPrefix(b, []byte{0x1f, 0x8b}) {
		reader, err = gzip.NewReader(bytes.NewReader(b))
	} else {
		reader, err = zlib.NewReader(bytes.NewReader(b))
	}
	if err != nil {
		return nil, err
	}
	defer reader.Close()
	result, err := io.ReadAll(io.LimitReader(reader, MaxResponse+1))
	if err != nil {
		return nil, err
	}
	if len(result) > MaxResponse {
		return nil, errors.New("decompressed response exceeds 2 MiB")
	}
	return s.uint8(result), nil
}
