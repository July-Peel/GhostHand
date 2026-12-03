package edgetts

import (
	"encoding/binary"
	"encoding/hex"
	"math/bits"
	"strings"
)

// Sec-MS-GEC v2 uses the protocol constants documented by rany2/edge-tts.
// https://github.com/rany2/edge-tts/blob/master/src/edge_tts/drm.py
var shaInitial = [8]uint32{
	0x6A09E667, 0xBB67AE85, 0x3C6EF372, 0xA54FF53A,
	0x510E527F, 0x9B05688C, 0x1F83D9AB, 0x5BE0CD19,
}

var shaPrefixState = [8]uint32{
	0xFD9FBEA2, 0x91243CE7, 0xBE499094, 0xCD2E1E0A,
	0x6C006F49, 0x04BD35AB, 0xFEB0A7E4, 0x03EFFBD2,
}

var shaPrefixSchedule = [...]uint32{
	0xEB24BF9E, 0x1558691F, 0xA0C09EE2, 0x0CFA32BA,
	0xA622EE8C, 0xD1DD9491, 0xC0DD25A0, 0xF9E70AB6,
	0xF0C31573, 0x7058CE4E, 0x7188E606, 0x00E5AB33,
	0xD258B060, 0x72766564,
}

var shaRound = [...]uint32{
	0x428A2F98, 0x71374491, 0xB5C0FBCF, 0xE9B5DBA5,
	0x3956C25B, 0x59F111F1, 0x923F82A4, 0xAB1C5ED5,
	0xD807AA98, 0x12835B01, 0x243185BE, 0x550C7DC3,
	0x72BE5D74, 0x80DEB1FE, 0x9BDC06A7, 0xC19BF174,
	0xE49B69C1, 0xEFBE4786, 0x0FC19DC6, 0x240CA1CC,
	0x2DE92C6F, 0x4A7484AA, 0x5CB0A9DC, 0x76F988DA,
	0x983E5152, 0xA831C66D, 0xB00327C8, 0xBF597FC7,
	0xC6E00BF3, 0xD5A79147, 0x06CA6351, 0x14292967,
	0x27B70A85, 0x2E1B2138, 0x4D2C6DFC, 0x53380D13,
	0x650A7354, 0x766A0ABB, 0x81C2C92E, 0x92722C85,
	0xA2BFE8A1, 0xA81A664B, 0xC24B8B70, 0xC76C51A3,
	0xD192E819, 0xD6990624, 0xF40E3585, 0x106AA070,
	0x19A4C116, 0x1E376C08, 0x2748774C, 0x34B0BCB5,
	0x391C0CB3, 0x4ED8AA4A, 0x5B9CCA4F, 0x682E6FF3,
	0x748F82EE, 0x78A5636F, 0x84C87814, 0x8CC70208,
	0x90BEFFFA, 0xA4506CEB, 0xBEF9A3F7, 0xC67178F2,
}

var cs64Prefix = [...][2]uint32{
	{0xE82E91B1, 0xB32700D0},
	{0x44DE24C6, 0x88DFF51D},
	{0x3BEB65BC, 0x29514038},
	{0xC89C5933, 0xB328CBDF},
	{0x8D1EC211, 0xD405B4D5},
	{0x314EF5D5, 0x26E55F3C},
	{0xE92491B1, 0x607801C6},
	{0xF0A5B9D5, 0x82B2C1FB},
	{0x06064CF3, 0xFA51A3DA},
	{0xDA79FA60, 0x207CC464},
	{0xBED20560, 0x3C3C74F3},
	{0x89F9C9F8, 0xD2D14B61},
	{0x35FA38C6, 0xBB04A2C1},
	{0xCB49E3C6, 0xC5626167},
}

const shaRound14 = 0xC9DC06A7

func sigma0(word uint32) uint32 {
	return bits.RotateLeft32(word, -7) ^ bits.RotateLeft32(word, -18) ^ (word >> 3)
}

func sigma1(word uint32) uint32 {
	return bits.RotateLeft32(word, -17) ^ bits.RotateLeft32(word, -19) ^ (word >> 10)
}

func expandSchedule(words *[64]uint32, start int) {
	for i := start; i < len(words); i++ {
		words[i] = sigma1(words[i-2]) + words[i-7] + sigma0(words[i-15]) + words[i-16]
	}
}

func shaCompress(hash *[8]uint32, state [8]uint32, words *[64]uint32, first int) {
	a, b, c, d, e, f, g, h := state[0], state[1], state[2], state[3], state[4], state[5], state[6], state[7]
	for i := first; i < len(words); i++ {
		constant := shaRound[i]
		if first == 14 && i == first {
			constant = shaRound14
		}
		sum1 := bits.RotateLeft32(e, -6) ^ bits.RotateLeft32(e, -11) ^ bits.RotateLeft32(e, -25)
		sum0 := bits.RotateLeft32(a, -2) ^ bits.RotateLeft32(a, -13) ^ bits.RotateLeft32(a, -22)
		t1 := h + sum1 + ((e & f) ^ (^e & g)) + constant + words[i]
		t2 := sum0 + ((a & b) ^ (a & c) ^ (b & c))
		a, b, c, d, e, f, g, h = t1+t2, a, b, c, d+t1, e, f, g
	}
	for i, word := range [8]uint32{a, b, c, d, e, f, g, h} {
		hash[i] += word
	}
}

func gecDigest(data []byte) [32]byte {
	// The first block contains a 57-byte prefix and the first seven input bytes.
	// Resume its compression after the precomputed prefix rounds.
	var words [64]uint32
	words[14] = uint32(data[0])<<16 | uint32(data[1])<<8 | uint32(data[2])
	words[15] = binary.BigEndian.Uint32(data[3:7])
	for i, base := range shaPrefixSchedule {
		j := i + 16
		words[j] = base + sigma1(words[j-2]) + words[j-7] + sigma0(words[j-15])
		switch j {
		case 16:
			words[j] += (sigma1(words[14]) ^ 0x000B92C0) - sigma1(words[14])
		case 29:
			words[j] += (sigma0(words[14]) ^ 0x059C0B80) - sigma0(words[14])
		}
	}
	words[30] = sigma1(words[28]) + words[23] + sigma0(words[15]) + words[14] + uint32(shaRound14)
	words[30] -= shaRound[14]
	expandSchedule(&words, 31)
	hash := shaInitial
	shaCompress(&hash, shaPrefixState, &words, 14)

	length := 57 + len(data)
	body := data[7:]
	padded := make([]byte, (len(body)+9+63)/64*64)
	copy(padded, body)
	padded[len(body)] = 0x80
	binary.BigEndian.PutUint64(padded[len(padded)-8:], uint64(length)*8)
	for offset := 0; offset < len(padded); offset += 64 {
		block := padded[offset : offset+64]
		for i := 0; i < 16; i++ {
			words[i] = binary.BigEndian.Uint32(block[i*4:])
		}
		expandSchedule(&words, 16)
		shaCompress(&hash, hash, &words, 0)
	}
	var digest [32]byte
	for i, word := range hash {
		binary.BigEndian.PutUint32(digest[i*4:], word)
	}
	return digest
}

func gecChecksum(data []byte, digest [32]byte) [8]byte {
	keys := [2]uint32{binary.LittleEndian.Uint32(digest[:]) | 1, binary.LittleEndian.Uint32(digest[4:]) | 1}
	factors := [2]uint32{keys[0] * 0x82893933, keys[1] * 0x82893933}
	message := make([]byte, (len(data)+1+7)/8*8)
	copy(message[1:], data)
	rol := func(word uint32) uint32 { return bits.RotateLeft32(word, 16) }
	offsetFactors := [2]uint32{0xEF0569FB, 0xC31713DB}
	values := make([][2]uint32, 0, len(cs64Prefix)+len(message)/4)
	for i, pair := range cs64Prefix {
		values = append(values, [2]uint32{pair[0] * factors[i%2], pair[1]})
	}
	for i := 0; i < len(message)/4; i++ {
		word := binary.LittleEndian.Uint32(message[i*4:])
		term, offset := word*keys[i%2], rol(word)*offsetFactors[i%2]
		if i == 0 {
			term += 0xF2F90B1A * factors[0]
			offset += 0x0B1A0000
		}
		values = append(values, [2]uint32{term, offset})
	}
	var state, sum, swap, swapSum uint32
	for i := 0; i < len(values); i += 2 {
		x, y := values[i], values[i+1]
		q := rol(x[0]+x[1]) * 0x76F50F34
		swapSum += rol(q)*0xC3EFEA97 + q
		q = rol(y[0]+y[1]) * 0x1881CE3C
		swap = rol(q)*0x35BD1EC9 + q
		swapSum += swap

		state = state*keys[0] + x[0]
		for _, constant := range [...]uint32{0xCF98B111, 0x87085B9F, 0x12CEB96D, 0x257E1D83} {
			state = rol(state) * constant
		}
		sum += state
		state = state*keys[1] + y[0]
		for _, constant := range [...]uint32{0xA27416F5, 0xD38396FF, 0x7C932B89, 0xBFA49F69} {
			state = rol(state) * constant
		}
		sum += state
	}
	var checksum [8]byte
	binary.LittleEndian.PutUint32(checksum[:], swap^state)
	binary.LittleEndian.PutUint32(checksum[4:], swapSum^sum)
	return checksum
}

func signatureV2(data []byte) string {
	digest := gecDigest(data)
	checksum := gecChecksum(data, digest)
	return strings.ToUpper(hex.EncodeToString(checksum[:]) + "-" + hex.EncodeToString(digest[:]))
}
