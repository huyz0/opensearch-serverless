import sys
def tlv(t, b):
    n=len(b)
    if n<128: l=bytes([n])
    elif n<256: l=bytes([0x81,n])
    else: l=bytes([0x82,n>>8,n&255])
    return bytes([t])+l+b
def oid(s):
    p=[int(x) for x in s.split('.')]
    out=bytes([40*p[0]+p[1]])
    for v in p[2:]:
        enc=[v&0x7f]; v>>=7
        while v: enc.insert(0,(v&0x7f)|0x80); v>>=7
        out+=bytes(enc)
    return tlv(6,out)
OIDS={'CN':'2.5.4.3','C':'2.5.4.6','L':'2.5.4.7','ST':'2.5.4.8','O':'2.5.4.10','OU':'2.5.4.11','STREET':'2.5.4.9','DC':'0.9.2342.19200300.100.1.25','UID':'0.9.2342.19200300.100.1.1','EMAIL':'1.2.840.113549.1.9.1','SERIAL':'2.5.4.5','T':'2.5.4.12'}
TYPES={'utf8':0x0c,'printable':0x13,'t61':0x14,'ia5':0x16,'bmp':0x1e,'universal':0x1c,'numeric':0x12,'visible':0x1a,'general':0x1b,'int':0x02,'octet':0x04}
def val(kind, s):
    if kind=='bmp': b=s.encode('utf-16-be')
    elif kind=='universal': b=s.encode('utf-32-be')
    elif kind=='t61': b=s.encode('latin-1')
    elif kind in('int','octet'): b=bytes.fromhex(s)
    else: b=s.encode('utf-8')
    return tlv(TYPES[kind], b)
def name(rdns):
    # rdns: list of list of (attr, kind, value), in encoded order
    return tlv(0x30, b''.join(tlv(0x31, b''.join(tlv(0x30, oid(OIDS.get(a,a))+val(k,v)) for a,k,v in rdn)) for rdn in rdns))
cases = {
 'plain': [[('C','printable','US')],[('O','utf8','Acme')],[('CN','utf8','alice')]],
 'escapes_mid': [[('CN','utf8','a,b+c"d\\e<f>g;h=i#j')]],
 'escapes_lead_hash': [[('CN','utf8','#lead')]],
 'escapes_lead_space': [[('CN','utf8',' lead')]],
 'escapes_trail_space': [[('CN','utf8','trail ')]],
 'escapes_start_specials': [[('CN','utf8',',x')],[('O','utf8','x;')]],
 'multi_rdn': [[('OU','utf8','b'),('CN','utf8','a')],[('O','utf8','z')]],
 'email': [[('EMAIL','ia5','a@b.c')],[('CN','utf8','alice')]],
 'dc_uid': [[('DC','ia5','com')],[('DC','ia5','acme')],[('UID','utf8','alice')]],
 'serial_title': [[('SERIAL','printable','123')],[('T','utf8','boss')]],
 'keyword_nonstring': [[('CN','int','0102')]],
 'printable': [[('CN','printable','Alice Q')]],
 't61_ascii': [[('CN','t61','alice')]],
 't61_latin1': [[('CN','t61','café')]],
 'bmp': [[('CN','bmp','alice')]],
 'universal': [[('CN','universal','alice')]],
 'numeric': [[('CN','numeric','123')]],
 'visible': [[('CN','visible','alice')]],
 'general': [[('CN','general','alice')]],
 'non_ascii': [[('CN','utf8','Jürgen 张')]],
 'nul': [[('CN','utf8','a\x00b')]],
 'cr_trail': [[('CN','utf8','a\r')]],
 'tab_mid': [[('CN','utf8','a\tb')]],
 'empty_value': [[('CN','utf8','')]],
 'unknown_oid': [[('1.2.3.4','utf8','x')],[('CN','utf8','alice')]],
 'empty_name': [],
 'long': [[('OU','utf8','x'*60)] for _ in range(8)]+[[('CN','utf8','alice')]],
}
for k,v in cases.items(): print(k, name(v).hex())
more = {
 'two_lead_spaces': [[('CN','utf8','  two')]],
 'two_trail_spaces': [[('CN','utf8','two  ')]],
 'single_space': [[('CN','utf8',' ')]],
 'cr_mid': [[('CN','utf8','a\rb')]],
 'cr_lead': [[('CN','utf8','\ra')]],
 'lead_hash_only_value': [[('CN','utf8','#')]],
 'del_char': [[('CN','utf8','a\x7fb')]],
 'c1_char': [[('CN','utf8','a\u0085b')]],
 'ls_char': [[('CN','utf8','a b')]],
 'ia5_high': [[('CN','ia5','café')]],
 'printable_bad': [[('CN','printable','a@b')]],
 'street_l_st': [[('STREET','utf8','1 Main')],[('L','utf8','X')],[('ST','utf8','Y')]],
 'long_512': [[('OU','utf8','x'*59)] for _ in range(8)]+[[('CN','utf8','alice')]],
 'oid_lead_zero_case': [[('2.5.4.97','utf8','x')]],
}
import sys
if len(sys.argv)>1:
    for k,v in more.items(): print(k, name(v).hex())

def name_raw(rdns):
    """A name whose values are given as whole DER encodings."""
    return tlv(0x30, b''.join(tlv(0x31, b''.join(tlv(0x30, oid(OIDS.get(a,a))+v) for a,v in rdn)) for rdn in rdns))
raw_cases = {
 'oid_sequence_value': [[('1.2.3.4', tlv(0x30, tlv(0x0c,b'x')))]],
 'oid_context_value': [[('1.2.3.4', tlv(0x80, b'xy'))]],
 'cn_sequence_value': [[('CN', tlv(0x30, tlv(0x0c,b'x')))]],
 'cn_context_value': [[('CN', tlv(0xa0, tlv(0x0c,b'x')))]],
}
if len(sys.argv)>1:
    for k,v in raw_cases.items(): print(k, name_raw(v).hex())

# Extra cases for the security plugin's principal (`principal.tsv`): keywords Java's
# X500Principal.toString() names that getName() prints as OIDs, values it quotes, and
# multi-valued RDNs in an order LdapName's Rdn re-sorts.
OIDS.update({'SURNAME':'2.5.4.4','GIVENNAME':'2.5.4.42','INITIALS':'2.5.4.43','GENERATION':'2.5.4.44','DNQ':'2.5.4.46','IP':'1.3.6.1.4.1.42.2.11.2.1'})
principal_cases = {
 'p_surname_given': [[('SURNAME','utf8','Doe')],[('GIVENNAME','utf8','Jane')],[('INITIALS','utf8','JD')],[('GENERATION','utf8','III')]],
 'p_dnq_ip': [[('DNQ','printable','q1')],[('IP','ia5','10.0.0.1')]],
 'p_multi_unsorted': [[('O','utf8','z'),('CN','utf8','a')]],
 'p_multi_same_type': [[('CN','utf8','b'),('CN','utf8','a')]],
 'p_multi_case': [[('ou','utf8','x'),('CN','utf8','y')]] if False else [[('UID','utf8','u'),('CN','utf8','c'),('DC','ia5','d')]],
 'p_multi_three_oid': [[('1.2.3.4','utf8','x'),('CN','utf8','c')]],
 'p_quote_mid': [[('CN','utf8','a"b')]],
 'p_space_mid': [[('CN','utf8','a b  c')]],
 'p_plus_eq': [[('CN','utf8','a+b=c')]],
 'p_semicolon': [[('CN','utf8','a;b')],[('O','utf8','x,y')]],
 'p_angle': [[('CN','utf8','<a>')]],
 'p_backslash': [[('CN','utf8','a\\b')]],
 'p_node_typical': [[('DC','ia5','com')],[('DC','ia5','example')],[('O','utf8','Example Com Inc.')],[('OU','utf8','Example Com Inc. Root CA')],[('CN','utf8','node-0.example.com')]],
 'p_hash_mid': [[('CN','utf8','a#b')]],
 'p_trail_hash': [[('CN','utf8','ab#')]],
 'p_email_printable': [[('EMAIL','ia5','n@x.io')],[('SERIAL','printable','7')],[('CN','utf8','n')]],
}
if len(sys.argv)>2:
    for k,v in principal_cases.items(): print(k, name(v).hex())
