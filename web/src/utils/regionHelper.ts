export interface RegionInfo {
  en: string
  zh: string
  code: string
  aliases?: string[]
}

// 地区emoji到名称的映射
export const emojiToRegionMap: Record<string, RegionInfo> = {
  '🇭🇰': {
    en: 'Hong Kong',
    zh: '香港',
    code: 'HK',
    aliases: ['hongkong'],
  },
  '🇨🇳': {
    en: 'China',
    zh: '中国',
    code: 'CN',
    aliases: ['中华人民共和国', 'prc'],
  },
  '🇺🇸': {
    en: 'United States',
    zh: '美国',
    code: 'US',
    aliases: ['usa', 'america', '美利坚'],
  },
  '🇯🇵': { en: 'Japan', zh: '日本', code: 'JP' },
  '🇰🇷': {
    en: 'South Korea',
    zh: '韩国',
    code: 'KR',
    aliases: ['korea', '南韩'],
  },
  '🇸🇬': { en: 'Singapore', zh: '新加坡', code: 'SG' },
  '🇹🇼': {
    en: 'Taiwan',
    zh: '台湾',
    code: 'TW',
    aliases: ['台灣'],
  },
  '🇬🇧': {
    en: 'United Kingdom',
    zh: '英国',
    code: 'GB',
    aliases: ['uk', 'britain', '英國'],
  },
  '🇩🇪': {
    en: 'Germany',
    zh: '德国',
    code: 'DE',
    aliases: ['deutschland', '德國'],
  },
  '🇫🇷': {
    en: 'France',
    zh: '法国',
    code: 'FR',
    aliases: ['法國'],
  },
  '🇨🇦': { en: 'Canada', zh: '加拿大', code: 'CA' },
  '🇦🇺': {
    en: 'Australia',
    zh: '澳大利亚',
    code: 'AU',
    aliases: ['澳洲'],
  },
  '🇷🇺': {
    en: 'Russia',
    zh: '俄罗斯',
    code: 'RU',
    aliases: ['俄國'],
  },
  '🇮🇳': { en: 'India', zh: '印度', code: 'IN' },
  '🇧🇷': { en: 'Brazil', zh: '巴西', code: 'BR' },
  '🇳🇱': {
    en: 'Netherlands',
    zh: '荷兰',
    code: 'NL',
    aliases: ['holland', '荷蘭'],
  },
  '🇮🇹': { en: 'Italy', zh: '意大利', code: 'IT' },
  '🇪🇸': { en: 'Spain', zh: '西班牙', code: 'ES' },
  '🇸🇪': { en: 'Sweden', zh: '瑞典', code: 'SE' },
  '🇳🇴': { en: 'Norway', zh: '挪威', code: 'NO' },
  '🇫🇮': {
    en: 'Finland',
    zh: '芬兰',
    code: 'FI',
    aliases: ['芬蘭'],
  },
  '🇨🇭': { en: 'Switzerland', zh: '瑞士', code: 'CH' },
  '🇦🇹': {
    en: 'Austria',
    zh: '奥地利',
    code: 'AT',
    aliases: ['奧地利'],
  },
  '🇧🇪': {
    en: 'Belgium',
    zh: '比利时',
    code: 'BE',
    aliases: ['比利時'],
  },
  '🇵🇹': { en: 'Portugal', zh: '葡萄牙', code: 'PT' },
  '🇬🇷': {
    en: 'Greece',
    zh: '希腊',
    code: 'GR',
    aliases: ['希臘'],
  },
  '🇹🇷': { en: 'Turkey', zh: '土耳其', code: 'TR' },
  '🇵🇱': {
    en: 'Poland',
    zh: '波兰',
    code: 'PL',
    aliases: ['波蘭'],
  },
  '🇨🇿': {
    en: 'Czech Republic',
    zh: '捷克',
    code: 'CZ',
    aliases: ['czech'],
  },
  '🇭🇺': { en: 'Hungary', zh: '匈牙利', code: 'HU' },
  '🇷🇴': {
    en: 'Romania',
    zh: '罗马尼亚',
    code: 'RO',
    aliases: ['羅馬尼亞'],
  },
  '🇧🇬': {
    en: 'Bulgaria',
    zh: '保加利亚',
    code: 'BG',
    aliases: ['保加利亞'],
  },
  '🇭🇷': {
    en: 'Croatia',
    zh: '克罗地亚',
    code: 'HR',
    aliases: ['克羅地亞'],
  },
  '🇸🇮': {
    en: 'Slovenia',
    zh: '斯洛文尼亚',
    code: 'SI',
    aliases: ['斯洛文尼亞'],
  },
  '🇸🇰': { en: 'Slovakia', zh: '斯洛伐克', code: 'SK' },
  '🇱🇻': {
    en: 'Latvia',
    zh: '拉脱维亚',
    code: 'LV',
    aliases: ['拉脫維亞'],
  },
  '🇱🇹': { en: 'Lithuania', zh: '立陶宛', code: 'LT' },
  '🇪🇪': {
    en: 'Estonia',
    zh: '爱沙尼亚',
    code: 'EE',
    aliases: ['愛沙尼亞'],
  },
  '🇲🇽': { en: 'Mexico', zh: '墨西哥', code: 'MX' },
  '🇦🇷': { en: 'Argentina', zh: '阿根廷', code: 'AR' },
  '🇨🇱': { en: 'Chile', zh: '智利', code: 'CL' },
  '🇨🇴': {
    en: 'Colombia',
    zh: '哥伦比亚',
    code: 'CO',
    aliases: ['哥倫比亞'],
  },
  '🇵🇪': {
    en: 'Peru',
    zh: '秘鲁',
    code: 'PE',
    aliases: ['秘魯'],
  },
  '🇻🇪': {
    en: 'Venezuela',
    zh: '委内瑞拉',
    code: 'VE',
    aliases: ['委內瑞拉'],
  },
  '🇺🇾': {
    en: 'Uruguay',
    zh: '乌拉圭',
    code: 'UY',
    aliases: ['烏拉圭'],
  },
  '🇪🇨': {
    en: 'Ecuador',
    zh: '厄瓜多尔',
    code: 'EC',
    aliases: ['厄瓜多爾'],
  },
  '🇧🇴': {
    en: 'Bolivia',
    zh: '玻利维亚',
    code: 'BO',
    aliases: ['玻利維亞'],
  },
  '🇵🇾': { en: 'Paraguay', zh: '巴拉圭', code: 'PY' },
  '🇬🇾': {
    en: 'Guyana',
    zh: '圭亚那',
    code: 'GY',
    aliases: ['圭亞那'],
  },
  '🇸🇷': {
    en: 'Suriname',
    zh: '苏里南',
    code: 'SR',
    aliases: ['蘇里南'],
  },
  '🇫🇰': {
    en: 'Falkland Islands',
    zh: '福克兰群岛',
    code: 'FK',
    aliases: ['falkland', '福克兰', '福克蘭'],
  },
  '🇬🇫': {
    en: 'French Guiana',
    zh: '法属圭亚那',
    code: 'GF',
    aliases: ['法屬圭亞那'],
  },
  '🇵🇦': {
    en: 'Panama',
    zh: '巴拿马',
    code: 'PA',
    aliases: ['巴拿馬'],
  },
  '🇨🇷': {
    en: 'Costa Rica',
    zh: '哥斯达黎加',
    code: 'CR',
    aliases: ['哥斯達黎加'],
  },
  '🇳🇮': { en: 'Nicaragua', zh: '尼加拉瓜', code: 'NI' },
  '🇭🇳': { en: 'Honduras', zh: '洪都拉斯', code: 'HN' },
  '🇬🇹': {
    en: 'Guatemala',
    zh: '危地马拉',
    code: 'GT',
    aliases: ['危地馬拉'],
  },
  '🇧🇿': {
    en: 'Belize',
    zh: '伯利兹',
    code: 'BZ',
    aliases: ['伯利茲'],
  },
  '🇸🇻': {
    en: 'El Salvador',
    zh: '萨尔瓦多',
    code: 'SV',
    aliases: ['薩爾瓦多'],
  },
  '🇯🇲': {
    en: 'Jamaica',
    zh: '牙买加',
    code: 'JM',
    aliases: ['牙買加'],
  },
  '🇨🇺': { en: 'Cuba', zh: '古巴', code: 'CU' },
  '🇩🇴': {
    en: 'Dominican Republic',
    zh: '多明尼加',
    code: 'DO',
    aliases: ['dominican'],
  },
  '🇭🇹': { en: 'Haiti', zh: '海地', code: 'HT' },
  '🇧🇸': {
    en: 'Bahamas',
    zh: '巴哈马',
    code: 'BS',
    aliases: ['巴哈馬'],
  },
  '🇧🇧': { en: 'Barbados', zh: '巴巴多斯', code: 'BB' },
  '🇹🇹': {
    en: 'Trinidad and Tobago',
    zh: '特立尼达和多巴哥',
    code: 'TT',
    aliases: ['trinidad', '特立尼达', '特立尼達'],
  },
  '🇵🇭': {
    en: 'Philippines',
    zh: '菲律宾',
    code: 'PH',
    aliases: ['菲律賓'],
  },
  '🇹🇭': {
    en: 'Thailand',
    zh: '泰国',
    code: 'TH',
    aliases: ['泰國'],
  },
  '🇻🇳': { en: 'Vietnam', zh: '越南', code: 'VN' },
  '🇲🇾': {
    en: 'Malaysia',
    zh: '马来西亚',
    code: 'MY',
    aliases: ['馬來西亞'],
  },
  '🇮🇩': {
    en: 'Indonesia',
    zh: '印度尼西亚',
    code: 'ID',
    aliases: ['印尼'],
  },
  '🇱🇦': {
    en: 'Laos',
    zh: '老挝',
    code: 'LA',
    aliases: ['老撾'],
  },
  '🇰🇭': { en: 'Cambodia', zh: '柬埔寨', code: 'KH' },
  '🇲🇲': {
    en: 'Myanmar',
    zh: '缅甸',
    code: 'MM',
    aliases: ['burma', '緬甸'],
  },
  '🇧🇳': {
    en: 'Brunei',
    zh: '文莱',
    code: 'BN',
    aliases: ['汶萊'],
  },
  '🇪🇬': { en: 'Egypt', zh: '埃及', code: 'EG' },
  '🇿🇦': { en: 'South Africa', zh: '南非', code: 'ZA' },
  '🇳🇬': {
    en: 'Nigeria',
    zh: '尼日利亚',
    code: 'NG',
    aliases: ['尼日利亞'],
  },
  '🇰🇪': {
    en: 'Kenya',
    zh: '肯尼亚',
    code: 'KE',
    aliases: ['肯亞'],
  },
  '🇪🇹': {
    en: 'Ethiopia',
    zh: '埃塞俄比亚',
    code: 'ET',
    aliases: ['埃塞俄比亞'],
  },
  '🇬🇭': {
    en: 'Ghana',
    zh: '加纳',
    code: 'GH',
    aliases: ['迦納'],
  },
  '🇺🇬': {
    en: 'Uganda',
    zh: '乌干达',
    code: 'UG',
    aliases: ['烏干達'],
  },
  '🇹🇿': {
    en: 'Tanzania',
    zh: '坦桑尼亚',
    code: 'TZ',
    aliases: ['坦尚尼亞'],
  },
  '🇷🇼': {
    en: 'Rwanda',
    zh: '卢旺达',
    code: 'RW',
    aliases: ['盧旺達'],
  },
  '🇿🇼': {
    en: 'Zimbabwe',
    zh: '津巴布韦',
    code: 'ZW',
    aliases: ['辛巴威'],
  },
  '🇿🇲': {
    en: 'Zambia',
    zh: '赞比亚',
    code: 'ZM',
    aliases: ['尚比亞'],
  },
  '🇧🇼': {
    en: 'Botswana',
    zh: '博茨瓦纳',
    code: 'BW',
    aliases: ['波札那'],
  },
  '🇳🇦': {
    en: 'Namibia',
    zh: '纳米比亚',
    code: 'NA',
    aliases: ['納米比亞'],
  },
  '🇲🇦': { en: 'Morocco', zh: '摩洛哥', code: 'MA' },
  '🇩🇿': {
    en: 'Algeria',
    zh: '阿尔及利亚',
    code: 'DZ',
    aliases: ['阿爾及利亞'],
  },
  '🇹🇳': { en: 'Tunisia', zh: '突尼斯', code: 'TN' },
  '🇱🇾': {
    en: 'Libya',
    zh: '利比亚',
    code: 'LY',
    aliases: ['利比亞'],
  },
  '🇸🇩': {
    en: 'Sudan',
    zh: '苏丹',
    code: 'SD',
    aliases: ['蘇丹'],
  },
  '🇸🇸': {
    en: 'South Sudan',
    zh: '南苏丹',
    code: 'SS',
    aliases: ['南蘇丹'],
  },
  '🇨🇩': {
    en: 'Democratic Republic of Congo',
    zh: '刚果民主共和国',
    code: 'CD',
    aliases: ['congo', 'drc', '刚果', '剛果'],
  },
  '🇨🇬': {
    en: 'Republic of Congo',
    zh: '刚果共和国',
    code: 'CG',
    aliases: ['congo', '刚果', '剛果'],
  },
  '🇨🇫': {
    en: 'Central African Republic',
    zh: '中非共和国',
    code: 'CF',
    aliases: ['central african', '中非'],
  },
  '🇨🇲': {
    en: 'Cameroon',
    zh: '喀麦隆',
    code: 'CM',
    aliases: ['喀麥隆'],
  },
  '🇹🇩': { en: 'Chad', zh: '乍得', code: 'TD' },
  '🇳🇪': {
    en: 'Niger',
    zh: '尼日尔',
    code: 'NE',
    aliases: ['尼日爾'],
  },
  '🇲🇱': {
    en: 'Mali',
    zh: '马里',
    code: 'ML',
    aliases: ['馬利'],
  },
  '🇧🇫': {
    en: 'Burkina Faso',
    zh: '布基纳法索',
    code: 'BF',
    aliases: ['burkina', '布吉納法索'],
  },
  '🇸🇳': {
    en: 'Senegal',
    zh: '塞内加尔',
    code: 'SN',
    aliases: ['塞內加爾'],
  },
  '🇬🇲': {
    en: 'Gambia',
    zh: '冈比亚',
    code: 'GM',
    aliases: ['甘比亞'],
  },
  '🇬🇼': {
    en: 'Guinea-Bissau',
    zh: '几内亚比绍',
    code: 'GW',
    aliases: ['幾內亞比索'],
  },
  '🇬🇳': {
    en: 'Guinea',
    zh: '几内亚',
    code: 'GN',
    aliases: ['幾內亞'],
  },
  '🇸🇱': { en: 'Sierra Leone', zh: '塞拉利昂', code: 'SL' },
  '🇱🇷': {
    en: 'Liberia',
    zh: '利比里亚',
    code: 'LR',
    aliases: ['賴比瑞亞'],
  },
  '🇨🇮': {
    en: 'Ivory Coast',
    zh: '科特迪瓦',
    code: 'CI',
    aliases: ['象牙海岸'],
  },
  '🇹🇬': { en: 'Togo', zh: '多哥', code: 'TG' },
  '🇧🇯': {
    en: 'Benin',
    zh: '贝宁',
    code: 'BJ',
    aliases: ['貝寧'],
  },
  '🇦🇨': { en: 'AC', zh: 'AC', code: 'AC' },
  '🇦🇩': { en: 'AD', zh: 'AD', code: 'AD' },
  '🇦🇪': { en: 'United Arab Emirates', zh: '阿联酋', code: 'AE' },
  '🇦🇫': { en: 'Afghanistan', zh: '阿富汗', code: 'AF' },
  '🇦🇬': { en: 'Antigua and Barbuda', zh: '安提瓜和巴布达', code: 'AG' },
  '🇦🇮': { en: 'Anguilla', zh: '安圭拉', code: 'AI' },
  '🇦🇱': { en: 'Albania', zh: '阿尔巴尼亚', code: 'AL' },
  '🇦🇲': { en: 'Armenia', zh: '亚美尼亚', code: 'AM' },
  '🇦🇴': { en: 'Angola', zh: '安哥拉', code: 'AO' },
  '🇦🇶': { en: 'Antarctica', zh: '南极洲', code: 'AQ' },
  '🇦🇸': { en: 'American Samoa', zh: '美属萨摩亚', code: 'AS' },
  '🇦🇼': { en: 'Aruba', zh: '阿鲁巴', code: 'AW' },
  '🇦🇽': { en: 'Åland Islands', zh: '奥兰群岛', code: 'AX' },
  '🇦🇿': { en: 'Azerbaijan', zh: '阿塞拜疆', code: 'AZ' },
  '🇧🇦': { en: 'Bosnia and Herzegovina', zh: '波黑', code: 'BA' },
  '🇧🇩': { en: 'Bangladesh', zh: '孟加拉国', code: 'BD' },
  '🇧🇭': { en: 'Bahrain', zh: '巴林', code: 'BH' },
  '🇧🇮': { en: 'Burundi', zh: '布隆迪', code: 'BI' },
  '🇧🇱': { en: 'Saint Barthélemy', zh: '圣巴泰勒米', code: 'BL' },
  '🇧🇲': { en: 'Bermuda', zh: '百慕大', code: 'BM' },
  '🇧🇶': { en: 'Caribbean Netherlands', zh: '荷属加勒比', code: 'BQ' },
  '🇧🇹': { en: 'Bhutan', zh: '不丹', code: 'BT' },
  '🇧🇻': { en: 'Bouvet Island', zh: '布韦岛', code: 'BV' },
  '🇧🇾': { en: 'Belarus', zh: '白俄罗斯', code: 'BY' },
  '🇨🇨': { en: 'Cocos Islands', zh: '科科斯群岛', code: 'CC' },
  '🇨🇰': { en: 'Cook Islands', zh: '库克群岛', code: 'CK' },
  '🇨🇵': { en: 'Clipperton Island', zh: '克利珀顿岛', code: 'CP' },
  '🇨🇻': { en: 'Cape Verde', zh: '佛得角', code: 'CV' },
  '🇨🇼': { en: 'Curaçao', zh: '库拉索', code: 'CW' },
  '🇨🇽': { en: 'Christmas Island', zh: '圣诞岛', code: 'CX' },
  '🇨🇾': { en: 'Cyprus', zh: '塞浦路斯', code: 'CY' },
  '🇩🇬': { en: 'Diego Garcia', zh: '迪戈加西亚', code: 'DG' },
  '🇩🇯': { en: 'Djibouti', zh: '吉布提', code: 'DJ' },
  '🇩🇰': { en: 'Denmark', zh: '丹麦', code: 'DK' },
  '🇩🇲': { en: 'Dominica', zh: '多米尼克', code: 'DM' },
  '🇪🇦': { en: 'Ceuta and Melilla', zh: '休达和梅利利亚', code: 'EA' },
  '🇪🇭': { en: 'Western Sahara', zh: '西撒哈拉', code: 'EH' },
  '🇪🇷': { en: 'Eritrea', zh: '厄立特里亚', code: 'ER' },
  '🇪🇺': { en: 'European Union', zh: '欧盟', code: 'EU' },
  '🇫🇯': { en: 'Fiji', zh: '斐济', code: 'FJ' },
  '🇫🇲': { en: 'Micronesia', zh: '密克罗尼西亚', code: 'FM' },
  '🇫🇴': { en: 'Faroe Islands', zh: '法罗群岛', code: 'FO' },
  '🇬🇦': { en: 'Gabon', zh: '加蓬', code: 'GA' },
  '🇬🇩': { en: 'Grenada', zh: '格林纳达', code: 'GD' },
  '🇬🇪': { en: 'Georgia', zh: '格鲁吉亚', code: 'GE' },
  '🇬🇬': { en: 'Guernsey', zh: '根西岛', code: 'GG' },
  '🇬🇮': { en: 'Gibraltar', zh: '直布罗陀', code: 'GI' },
  '🇬🇱': { en: 'Greenland', zh: '格陵兰', code: 'GL' },
  '🇬🇵': { en: 'Guadeloupe', zh: '瓜德罗普', code: 'GP' },
  '🇬🇶': { en: 'Equatorial Guinea', zh: '赤道几内亚', code: 'GQ' },
  '🇬🇸': { en: 'South Georgia', zh: '南乔治亚', code: 'GS' },
  '🇬🇺': { en: 'Guam', zh: '关岛', code: 'GU' },
  '🇭🇲': { en: 'Heard Island', zh: '赫德岛', code: 'HM' },
  '🇮🇨': { en: 'Canary Islands', zh: '加那利群岛', code: 'IC' },
  '🇮🇪': { en: 'Ireland', zh: '爱尔兰', code: 'IE' },
  '🇮🇱': { en: 'Israel', zh: '以色列', code: 'IL' },
  '🇮🇲': { en: 'Isle of Man', zh: '马恩岛', code: 'IM' },
  '🇮🇴': { en: 'British Indian Ocean Territory', zh: '英属印度洋领地', code: 'IO' },
  '🇮🇶': { en: 'Iraq', zh: '伊拉克', code: 'IQ' },
  '🇮🇷': { en: 'Iran', zh: '伊朗', code: 'IR' },
  '🇮🇸': { en: 'Iceland', zh: '冰岛', code: 'IS' },
  '🇯🇪': { en: 'Jersey', zh: '泽西岛', code: 'JE' },
  '🇯🇴': { en: 'Jordan', zh: '约旦', code: 'JO' },
  '🇰🇬': { en: 'Kyrgyzstan', zh: '吉尔吉斯斯坦', code: 'KG' },
  '🇰🇮': { en: 'Kiribati', zh: '基里巴斯', code: 'KI' },
  '🇰🇲': { en: 'Comoros', zh: '科摩罗', code: 'KM' },
  '🇰🇳': { en: 'Saint Kitts and Nevis', zh: '圣基茨和尼维斯', code: 'KN' },
  '🇰🇵': { en: 'North Korea', zh: '朝鲜', code: 'KP' },
  '🇰🇼': { en: 'Kuwait', zh: '科威特', code: 'KW' },
  '🇰🇾': { en: 'Cayman Islands', zh: '开曼群岛', code: 'KY' },
  '🇰🇿': { en: 'Kazakhstan', zh: '哈萨克斯坦', code: 'KZ' },
  '🇱🇧': { en: 'Lebanon', zh: '黎巴嫩', code: 'LB' },
  '🇱🇨': { en: 'Saint Lucia', zh: '圣卢西亚', code: 'LC' },
  '🇱🇮': { en: 'Liechtenstein', zh: '列支敦士登', code: 'LI' },
  '🇱🇰': { en: 'Sri Lanka', zh: '斯里兰卡', code: 'LK' },
  '🇱🇸': { en: 'Lesotho', zh: '莱索托', code: 'LS' },
  '🇱🇺': { en: 'Luxembourg', zh: '卢森堡', code: 'LU' },
  '🇲🇨': { en: 'Monaco', zh: '摩纳哥', code: 'MC' },
  '🇲🇩': { en: 'Moldova', zh: '摩尔多瓦', code: 'MD' },
  '🇲🇪': { en: 'Montenegro', zh: '黑山', code: 'ME' },
  '🇲🇫': { en: 'Saint Martin', zh: '法属圣马丁', code: 'MF' },
  '🇲🇬': { en: 'Madagascar', zh: '马达加斯加', code: 'MG' },
  '🇲🇭': { en: 'Marshall Islands', zh: '马绍尔群岛', code: 'MH' },
  '🇲🇰': { en: 'North Macedonia', zh: '北马其顿', code: 'MK' },
  '🇲🇳': { en: 'Mongolia', zh: '蒙古', code: 'MN' },
  '🇲🇴': { en: 'Macau', zh: '澳门', code: 'MO' },
  '🇲🇵': { en: 'Northern Mariana Islands', zh: '北马里亚纳群岛', code: 'MP' },
  '🇲🇶': { en: 'Martinique', zh: '马提尼克', code: 'MQ' },
  '🇲🇷': { en: 'Mauritania', zh: '毛里塔尼亚', code: 'MR' },
  '🇲🇸': { en: 'Montserrat', zh: '蒙特塞拉特', code: 'MS' },
  '🇲🇹': { en: 'Malta', zh: '马耳他', code: 'MT' },
  '🇲🇺': { en: 'Mauritius', zh: '毛里求斯', code: 'MU' },
  '🇲🇻': { en: 'Maldives', zh: '马尔代夫', code: 'MV' },
  '🇲🇼': { en: 'Malawi', zh: '马拉维', code: 'MW' },
  '🇲🇿': { en: 'Mozambique', zh: '莫桑比克', code: 'MZ' },
  '🇳🇨': { en: 'New Caledonia', zh: '新喀里多尼亚', code: 'NC' },
  '🇳🇫': { en: 'Norfolk Island', zh: '诺福克岛', code: 'NF' },
  '🇳🇵': { en: 'Nepal', zh: '尼泊尔', code: 'NP' },
  '🇳🇷': { en: 'Nauru', zh: '瑙鲁', code: 'NR' },
  '🇳🇺': { en: 'Niue', zh: '纽埃', code: 'NU' },
  '🇳🇿': { en: 'New Zealand', zh: '新西兰', code: 'NZ' },
  '🇴🇲': { en: 'Oman', zh: '阿曼', code: 'OM' },
  '🇵🇫': { en: 'French Polynesia', zh: '法属波利尼西亚', code: 'PF' },
  '🇵🇬': { en: 'Papua New Guinea', zh: '巴布亚新几内亚', code: 'PG' },
  '🇵🇰': { en: 'Pakistan', zh: '巴基斯坦', code: 'PK' },
  '🇵🇲': { en: 'Saint Pierre and Miquelon', zh: '圣皮埃尔和密克隆', code: 'PM' },
  '🇵🇳': { en: 'Pitcairn Islands', zh: '皮特凯恩群岛', code: 'PN' },
  '🇵🇷': { en: 'Puerto Rico', zh: '波多黎各', code: 'PR' },
  '🇵🇸': { en: 'Palestine', zh: '巴勒斯坦', code: 'PS' },
  '🇵🇼': { en: 'Palau', zh: '帕劳', code: 'PW' },
  '🇶🇦': { en: 'Qatar', zh: '卡塔尔', code: 'QA' },
  '🇷🇪': { en: 'Réunion', zh: '留尼汪', code: 'RE' },
  '🇷🇸': { en: 'Serbia', zh: '塞尔维亚', code: 'RS' },
  '🇸🇦': { en: 'Saudi Arabia', zh: '沙特阿拉伯', code: 'SA' },
  '🇸🇧': { en: 'Solomon Islands', zh: '所罗门群岛', code: 'SB' },
  '🇸🇨': { en: 'Seychelles', zh: '塞舌尔', code: 'SC' },
  '🇸🇭': { en: 'Saint Helena', zh: '圣赫勒拿', code: 'SH' },
  '🇸🇯': { en: 'Svalbard and Jan Mayen', zh: '斯瓦尔巴和扬马延', code: 'SJ' },
  '🇸🇲': { en: 'San Marino', zh: '圣马力诺', code: 'SM' },
  '🇸🇴': { en: 'Somalia', zh: '索马里', code: 'SO' },
  '🇸🇹': { en: 'São Tomé and Príncipe', zh: '圣多美和普林西比', code: 'ST' },
  '🇸🇽': { en: 'Sint Maarten', zh: '荷属圣马丁', code: 'SX' },
  '🇸🇾': { en: 'Syria', zh: '叙利亚', code: 'SY' },
  '🇸🇿': { en: 'Eswatini', zh: '斯威士兰', code: 'SZ' },
  '🇹🇦': { en: 'Tristan da Cunha', zh: '特里斯坦 - 达库尼亚', code: 'TA' },
  '🇹🇨': { en: 'Turks and Caicos Islands', zh: '特克斯和凯科斯群岛', code: 'TC' },
  '🇹🇫': { en: 'French Southern Territories', zh: '法属南部领地', code: 'TF' },
  '🇹🇯': { en: 'Tajikistan', zh: '塔吉克斯坦', code: 'TJ' },
  '🇹🇰': { en: 'Tokelau', zh: '托克劳', code: 'TK' },
  '🇹🇱': { en: 'Timor-Leste', zh: '东帝汶', code: 'TL' },
  '🇹🇲': { en: 'Turkmenistan', zh: '土库曼斯坦', code: 'TM' },
  '🇹🇴': { en: 'Tonga', zh: '汤加', code: 'TO' },
  '🇹🇻': { en: 'Tuvalu', zh: '图瓦卢', code: 'TV' },
  '🇺🇦': { en: 'Ukraine', zh: '乌克兰', code: 'UA' },
  '🇺🇲': { en: 'U.S. Minor Outlying Islands', zh: '美国本土外小岛屿', code: 'UM' },
  '🇺🇳': { en: 'United Nations', zh: '联合国', code: 'UN' },
  '🇺🇿': { en: 'Uzbekistan', zh: '乌兹别克斯坦', code: 'UZ' },
  '🇻🇦': { en: 'Vatican City', zh: '梵蒂冈', code: 'VA' },
  '🇻🇨': { en: 'Saint Vincent and the Grenadines', zh: '圣文森特和格林纳丁斯', code: 'VC' },
  '🇻🇬': { en: 'British Virgin Islands', zh: '英属维尔京群岛', code: 'VG' },
  '🇻🇮': { en: 'U.S. Virgin Islands', zh: '美属维尔京群岛', code: 'VI' },
  '🇻🇺': { en: 'Vanuatu', zh: '瓦努阿图', code: 'VU' },
  '🇼🇫': { en: 'Wallis and Futuna', zh: '瓦利斯和富图纳', code: 'WF' },
  '🇼🇸': { en: 'Samoa', zh: '萨摩亚', code: 'WS' },
  '🇽🇰': { en: 'Kosovo', zh: '科索沃', code: 'XK' },
  '🇾🇪': { en: 'Yemen', zh: '也门', code: 'YE' },
  '🇾🇹': { en: 'Mayotte', zh: '马约特', code: 'YT' },
}

const REGION_CODE_PATTERN = /^[a-z]{2}$/i
const REGIONAL_INDICATOR_FLAG_PATTERN = /^[\u{1F1E6}-\u{1F1FF}]{2}$/u
const regionByCode = new Map<string, RegionInfo>(
  Object.values(emojiToRegionMap).map(info => [info.code, info]),
)

export function resolveRegionCode(region: string | undefined | null): string | null {
  const trimmed = (region ?? '').trim()
  if (!trimmed)
    return null
  const info = emojiToRegionMap[trimmed]
  if (info)
    return info.code
  if (REGIONAL_INDICATOR_FLAG_PATTERN.test(trimmed)) {
    return Array.from(
      trimmed,
      char => String.fromCharCode((char.codePointAt(0) ?? 0) - 0x1F1E6 + 0x41),
    ).join('')
  }
  return REGION_CODE_PATTERN.test(trimmed)
    ? trimmed.toUpperCase()
    : null
}

export function getRegionZhName(code: string): string {
  return regionByCode.get(code)?.zh ?? ''
}

/**
 * 检查地区emoji是否匹配搜索词
 */
export function isRegionMatch(regionEmoji: string, searchTerm: string): boolean {
  const lowerSearchTerm = searchTerm.toLowerCase().trim()

  if (regionEmoji === searchTerm)
    return true

  const regionInfo = emojiToRegionMap[regionEmoji]
  if (!regionInfo)
    return regionEmoji.toLowerCase().includes(lowerSearchTerm)

  if (regionInfo.code.toLowerCase().includes(lowerSearchTerm))
    return true

  if (regionInfo.en.toLowerCase().includes(lowerSearchTerm))
    return true

  if (regionInfo.zh.toLowerCase().includes(lowerSearchTerm))
    return true

  return (regionInfo.aliases ?? []).some(alias =>
    alias.toLowerCase().includes(lowerSearchTerm),
  )
}

/**
 * 获取地区的显示名称
 */
export function getRegionDisplayName(regionEmoji: string, language: 'en' | 'zh' = 'zh'): string {
  const regionInfo = emojiToRegionMap[regionEmoji]
    ?? (regionEmoji.trim().toUpperCase() === 'HK'
      ? regionByCode.get('HK')
      : undefined)
  if (!regionInfo)
    return regionEmoji

  return language === 'zh'
    ? regionInfo.zh
    : regionInfo.en
}

/**
 * 获取地区代码
 */
export function getRegionCode(regionEmoji: string): string {
  return resolveRegionCode(regionEmoji) ?? regionEmoji
}

const flagCodes = new Set(Object.values(emojiToRegionMap).map(({ code }) => code.toLowerCase()))
const flagFileAliases: Record<string, string> = {
  ac: 'sh-ac',
  ea: 'es',
  ta: 'sh-ta',
}

/**
 * 获取已打包的地区国旗图片路径，未知地区使用占位图。
 */
export function getFlagSrc(region: string): string {
  const code = getRegionCode(region.trim()).toLowerCase()
  const filename = flagCodes.has(code)
    ? (flagFileAliases[code] ?? code)
    : 'xx'
  return `/assets/flags/${filename}.svg`
}
